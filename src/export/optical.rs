use super::{DiscStatus, Drive, Progress, Study, copy, visit};
use crate::i18n::tr;
use anyhow::{Context, Result, ensure};
use std::{
    ffi::c_void,
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    sync::{Arc, Mutex, atomic::Ordering::Relaxed},
};
use windows::{
    Win32::{
        Foundation::{
            DISP_E_BADPARAMCOUNT, DISP_E_MEMBERNOTFOUND, DISP_E_TYPEMISMATCH, DISP_E_UNKNOWNNAME,
            E_NOTIMPL, E_POINTER, S_FALSE, S_OK, STG_E_ACCESSDENIED, STG_E_INVALIDFUNCTION,
            STG_E_READFAULT, STG_E_WRITEFAULT, VARIANT_FALSE, VARIANT_TRUE,
        },
        Storage::Imapi::*,
        System::Com::*,
        System::Variant::{VT_DISPATCH, VT_UNKNOWN},
    },
    core::{BSTR, GUID, HRESULT, IUnknown, Interface, PCWSTR, VARIANT, implement},
};

struct Apartment;

impl Apartment {
    fn new() -> windows::core::Result<Self> {
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok()? };
        Ok(Self)
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

unsafe fn recorder(id: &BSTR) -> windows::core::Result<IDiscRecorder2> {
    let recorder: IDiscRecorder2 =
        unsafe { CoCreateInstance(&MsftDiscRecorder2, None, CLSCTX_INPROC_SERVER)? };
    unsafe { recorder.InitializeDiscRecorder(id)? };
    Ok(recorder)
}

pub(super) fn drives() -> Result<Vec<Drive>> {
    let _apartment = Apartment::new()?;
    unsafe {
        let master: IDiscMaster2 = CoCreateInstance(&MsftDiscMaster2, None, CLSCTX_INPROC_SERVER)?;
        let mut drives = Vec::new();
        for index in 0..master.Count()? {
            let id = master.get_Item(index)?;
            let Ok(drive) = recorder(&id) else { continue };
            let format: IDiscFormat2Data =
                CoCreateInstance(&MsftDiscFormat2Data, None, CLSCTX_INPROC_SERVER)?;
            if format.IsRecorderSupported(&drive)? == VARIANT_TRUE {
                let product = drive.ProductId().unwrap_or_default();
                let vendor = drive.VendorId().unwrap_or_default();
                drives.push(Drive {
                    id: id.to_string(),
                    label: format!(
                        "{} · {} {}",
                        index + 1,
                        vendor.to_string().trim(),
                        product.to_string().trim()
                    ),
                });
            }
        }
        Ok(drives)
    }
}

pub(super) fn write(studies: &[Study], device: &str, progress: &Progress) -> Result<()> {
    let _apartment = Apartment::new()?;
    // The spool is unnamed and closed on process exit. IMAPI reads file data by
    // range, so decrypting a Vault study needs neither named copies nor extra RAM.
    let spool = Arc::new(Mutex::new(tempfile::tempfile()?));
    unsafe {
        let recorder = recorder(&BSTR::from(device))?;
        let format: IDiscFormat2Data =
            CoCreateInstance(&MsftDiscFormat2Data, None, CLSCTX_INPROC_SERVER)?;
        format.SetClientName(&BSTR::from("Voxel"))?;
        format.SetRecorder(&recorder)?;
        ensure_media(&format, &recorder)?;
        let free = format.FreeSectorsOnMedia()?;
        ensure!(free > 0, "The disc has no writable space");
        let image: IFileSystemImage =
            CoCreateInstance(&MsftFileSystemImage, None, CLSCTX_INPROC_SERVER)?;
        image.ChooseImageDefaults(&recorder)?;
        image.SetFreeMediaBlocks(free)?;
        image.SetStageFiles(VARIANT_FALSE)?;
        image.SetVolumeName(&BSTR::from("VOXEL_DICOM"))?;
        image.SetFileSystemsToCreate(FsiFileSystemUDF)?;
        image.SetUDFRevision(0x102)?;
        let root = image.Root()?;
        let mut previous = String::new();
        visit(
            studies,
            progress,
            true,
            None,
            |directory, name, size, _, input| {
                ensure!(
                    progress.bytes.load(Relaxed).saturating_add(size) <= free as u64 * 2048,
                    "{}",
                    tr(
                        "Исследования не помещаются на диск",
                        "The studies do not fit on the disc"
                    )
                );
                let start = {
                    let mut file = spool
                        .lock()
                        .map_err(|_| io::Error::other("Optical spool unavailable"))?;
                    let start = file.seek(SeekFrom::End(0))?;
                    copy(input, &mut *file, size, progress)?;
                    start
                };
                if previous != directory {
                    root.AddDirectory(&BSTR::from(directory))?;
                    previous = directory.to_owned();
                }
                let stream: IStream = DiscStream::new(spool.clone(), start, size, 0).into();
                root.AddFile(&BSTR::from(format!("{directory}\\{name}")), &stream)?;
                Ok(())
            },
        )?;
        progress.check()?;
        let result = image.CreateResultImage().context(tr(
            "Не удалось собрать образ диска",
            "Could not build the disc image",
        ))?;
        ensure_media(&format, &recorder)?;
        ensure!(
            result.TotalBlocks()? <= format.FreeSectorsOnMedia()?,
            "{}",
            tr(
                "Исследования не помещаются на диск",
                "The studies do not fit on the disc"
            )
        );
        format.SetForceMediaToBeClosed(VARIANT_TRUE)?;
        let verifier: IBurnVerification = format.cast()?;
        verifier.SetBurnVerificationLevel(IMAPI_BURN_VERIFICATION_FULL)?;
        let stream = result.ImageStream()?;
        let events = Subscription::new(&format, progress.disc.clone()).ok();
        if events.is_none()
            && let Ok(mut status) = progress.disc.lock()
        {
            *status = DiscStatus::Writing(None);
        }
        progress.burning.store(true, Relaxed);
        progress.check()?;
        format.Write(&stream).context(tr(
            "Ошибка записи или проверки диска",
            "Could not write or verify the disc",
        ))?;
    }
    Ok(())
}

struct Subscription {
    point: IConnectionPoint,
    cookie: u32,
}

impl Subscription {
    fn new(
        format: &IDiscFormat2Data,
        progress: Arc<Mutex<DiscStatus>>,
    ) -> windows::core::Result<Self> {
        let container: IConnectionPointContainer = format.cast()?;
        let sink: DDiscFormat2DataEvents = BurnEvents(progress).into();
        unsafe {
            let point = container.FindConnectionPoint(&DDiscFormat2DataEvents::IID)?;
            let cookie = point.Advise(&sink)?;
            Ok(Self { point, cookie })
        }
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        let _ = unsafe { self.point.Unadvise(self.cookie) };
    }
}

#[implement(DDiscFormat2DataEvents)]
struct BurnEvents(Arc<Mutex<DiscStatus>>);

impl BurnEvents {
    fn update_progress(&self, args: &IUnknown) -> windows::core::Result<()> {
        let args: IDiscFormat2DataEventArgs = args.cast()?;
        let status = match unsafe { args.CurrentAction()? } {
            IMAPI_FORMAT2_DATA_WRITE_ACTION_WRITING_DATA => {
                let fraction = unsafe { args.SectorCount().ok() }
                    .filter(|&count| count > 0)
                    .zip(unsafe { args.StartLba().ok().zip(args.LastWrittenLba().ok()) })
                    .map(|(count, (start, last))| {
                        let written =
                            (i64::from(last) - i64::from(start) + 1).clamp(0, i64::from(count));
                        written as f32 / count as f32
                    });
                DiscStatus::Writing(fraction)
            }
            IMAPI_FORMAT2_DATA_WRITE_ACTION_FINALIZATION
            | IMAPI_FORMAT2_DATA_WRITE_ACTION_COMPLETED => DiscStatus::Finalizing,
            IMAPI_FORMAT2_DATA_WRITE_ACTION_VERIFYING => DiscStatus::Verifying,
            _ => DiscStatus::Preparing,
        };
        if let Ok(mut progress) = self.0.lock() {
            *progress = status;
        }
        Ok(())
    }
}

impl DDiscFormat2DataEvents_Impl for BurnEvents_Impl {
    fn Update(
        &self,
        _: Option<&IDispatch>,
        progress: Option<&IDispatch>,
    ) -> windows::core::Result<()> {
        if let Some(progress) = progress {
            let _ = self.update_progress(progress);
        }
        Ok(())
    }
}

impl IDispatch_Impl for BurnEvents_Impl {
    fn GetTypeInfoCount(&self) -> windows::core::Result<u32> {
        Ok(0)
    }

    fn GetTypeInfo(&self, _: u32, _: u32) -> windows::core::Result<ITypeInfo> {
        Err(E_NOTIMPL.into())
    }

    fn GetIDsOfNames(
        &self,
        _: *const GUID,
        _: *const PCWSTR,
        _: u32,
        _: u32,
        _: *mut i32,
    ) -> windows::core::Result<()> {
        Err(DISP_E_UNKNOWNNAME.into())
    }

    fn Invoke(
        &self,
        member: i32,
        _: *const GUID,
        _: u32,
        _: DISPATCH_FLAGS,
        params: *const DISPPARAMS,
        _: *mut VARIANT,
        _: *mut EXCEPINFO,
        _: *mut u32,
    ) -> windows::core::Result<()> {
        // DDiscFormat2DataEvents::Update(object, progress). IDispatch arguments are reversed.
        const UPDATE: i32 = 0x200;
        if member != UPDATE {
            return Err(DISP_E_MEMBERNOTFOUND.into());
        }
        let params = unsafe { params.as_ref() }.ok_or(E_POINTER)?;
        if params.cArgs != 2 || params.rgvarg.is_null() {
            return Err(DISP_E_BADPARAMCOUNT.into());
        }
        let arg = unsafe { (*params.rgvarg).as_raw().Anonymous.Anonymous };
        let pointer = match arg.vt {
            vt if vt == VT_DISPATCH.0 => unsafe { arg.Anonymous.pdispVal },
            vt if vt == VT_UNKNOWN.0 => unsafe { arg.Anonymous.punkVal },
            _ => return Err(DISP_E_TYPEMISMATCH.into()),
        };
        let progress = unsafe { IUnknown::from_raw_borrowed(&pointer) }.ok_or(E_POINTER)?;
        let _ = self.update_progress(progress);
        Ok(())
    }
}

unsafe fn ensure_media(format: &IDiscFormat2Data, recorder: &IDiscRecorder2) -> Result<()> {
    ensure!(
        unsafe { format.IsCurrentMediaSupported(recorder)? } == VARIANT_TRUE,
        "{}",
        tr(
            "Вставьте чистый записываемый CD/DVD",
            "Insert a blank recordable CD/DVD"
        )
    );
    ensure!(
        unsafe { format.MediaPhysicallyBlank()? } == VARIANT_TRUE,
        "{}",
        tr(
            "Для записи требуется чистый диск",
            "A blank disc is required"
        )
    );
    Ok(())
}

#[implement(IStream)]
struct DiscStream {
    file: Arc<Mutex<File>>,
    start: u64,
    size: u64,
    position: Mutex<u64>,
}

impl DiscStream {
    fn new(file: Arc<Mutex<File>>, start: u64, size: u64, position: u64) -> Self {
        Self {
            file,
            start,
            size,
            position: Mutex::new(position),
        }
    }

    fn read_chunk(&self, buffer: &mut [u8]) -> windows::core::Result<usize> {
        let mut position = self.position.lock().map_err(|_| STG_E_READFAULT)?;
        let count = self.size.saturating_sub(*position).min(buffer.len() as u64) as usize;
        if count == 0 {
            return Ok(0);
        }
        let mut file = self.file.lock().map_err(|_| STG_E_READFAULT)?;
        file.seek(SeekFrom::Start(self.start + *position))
            .map_err(|_| STG_E_READFAULT)?;
        file.read_exact(&mut buffer[..count])
            .map_err(|_| STG_E_READFAULT)?;
        *position += count as u64;
        Ok(count)
    }
}

impl ISequentialStream_Impl for DiscStream_Impl {
    fn Read(&self, destination: *mut c_void, size: u32, read: *mut u32) -> HRESULT {
        if !read.is_null() {
            unsafe { *read = 0 };
        }
        if size == 0 {
            return S_OK;
        }
        if destination.is_null() {
            return E_POINTER;
        }
        let buffer =
            unsafe { std::slice::from_raw_parts_mut(destination.cast::<u8>(), size as usize) };
        match self.read_chunk(buffer) {
            Ok(count) => {
                if !read.is_null() {
                    unsafe { *read = count as u32 };
                }
                if count == buffer.len() { S_OK } else { S_FALSE }
            }
            Err(error) => error.code(),
        }
    }

    fn Write(&self, _: *const c_void, _: u32, written: *mut u32) -> HRESULT {
        if !written.is_null() {
            unsafe { *written = 0 };
        }
        STG_E_ACCESSDENIED
    }
}

impl IStream_Impl for DiscStream_Impl {
    fn Seek(
        &self,
        offset: i64,
        origin: STREAM_SEEK,
        new_position: *mut u64,
    ) -> windows::core::Result<()> {
        let mut position = self.position.lock().map_err(|_| STG_E_READFAULT)?;
        let base = match origin {
            STREAM_SEEK_SET => 0,
            STREAM_SEEK_CUR => *position,
            STREAM_SEEK_END => self.size,
            _ => return Err(STG_E_INVALIDFUNCTION.into()),
        };
        *position = base
            .checked_add_signed(offset)
            .ok_or(STG_E_INVALIDFUNCTION)?;
        if !new_position.is_null() {
            unsafe { *new_position = *position };
        }
        Ok(())
    }

    fn SetSize(&self, _: u64) -> windows::core::Result<()> {
        Err(STG_E_ACCESSDENIED.into())
    }

    fn CopyTo(
        &self,
        other: Option<&IStream>,
        count: u64,
        read: *mut u64,
        written: *mut u64,
    ) -> windows::core::Result<()> {
        let other = other.ok_or(E_POINTER)?;
        let mut buffer = vec![0u8; 64 * 1024];
        let mut total_read = 0;
        let mut total_written = 0;
        if !read.is_null() {
            unsafe { *read = 0 };
        }
        if !written.is_null() {
            unsafe { *written = 0 };
        }
        while total_read < count {
            let request = (count - total_read).min(buffer.len() as u64) as usize;
            let block = self.read_chunk(&mut buffer[..request])?;
            if block == 0 {
                break;
            }
            total_read += block as u64;
            if !read.is_null() {
                unsafe { *read = total_read };
            }
            let mut used = 0;
            unsafe {
                other
                    .Write(buffer.as_ptr().cast(), block as u32, Some(&mut used))
                    .ok()?
            };
            total_written += u64::from(used);
            if !written.is_null() {
                unsafe { *written = total_written };
            }
            if used as usize != block {
                return Err(STG_E_WRITEFAULT.into());
            }
        }
        Ok(())
    }

    fn Commit(&self, _: &STGC) -> windows::core::Result<()> {
        Ok(())
    }
    fn Revert(&self) -> windows::core::Result<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }
    fn LockRegion(&self, _: u64, _: u64, _: &LOCKTYPE) -> windows::core::Result<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }
    fn UnlockRegion(&self, _: u64, _: u64, _: u32) -> windows::core::Result<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }

    fn Stat(&self, stat: *mut STATSTG, _: &STATFLAG) -> windows::core::Result<()> {
        if stat.is_null() {
            return Err(E_POINTER.into());
        }
        unsafe {
            *stat = STATSTG {
                r#type: STGTY_STREAM.0 as u32,
                cbSize: self.size,
                grfMode: STGM_READ,
                ..Default::default()
            };
        }
        Ok(())
    }

    fn Clone(&self) -> windows::core::Result<IStream> {
        let position = *self.position.lock().map_err(|_| STG_E_READFAULT)?;
        Ok(DiscStream::new(self.file.clone(), self.start, self.size, position).into())
    }
}
