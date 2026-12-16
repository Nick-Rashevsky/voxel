//! Desktop update lifecycle. A worker owns network and staging I/O. Only a
//! confirmed package can reach finish(), after the native event loop returns.
#[cfg(target_os = "linux")]
mod linux;
mod service;

use crate::i18n::tr;
use anyhow::{Result, ensure};
use eframe::egui::{self, Context, Ui};
use service::{Offer, Progress, RELEASES};
use std::{
    fs::File,
    path::PathBuf,
    sync::{Arc, Mutex, atomic::Ordering},
    time::Duration,
};
use tempfile::TempDir;

struct Package {
    offer: Offer,
    dir: TempDir,
    #[cfg(target_os = "linux")]
    archive: File,
}

impl Package {
    #[cfg(windows)]
    fn path(&self) -> PathBuf {
        self.dir.path().join("setup.exe")
    }

    fn prepare(offer: Offer, progress: &Progress) -> Result<Self> {
        let parent = destination()?;
        ensure!(fs2::available_space(&parent)? > offer.asset.size + 768 * 1024 * 1024);
        let dir = tempfile::Builder::new()
            .prefix(".voxel-update-")
            .tempdir_in(parent)?;
        #[cfg(target_os = "linux")]
        {
            // No pathname can be exchanged between verification and extraction.
            let archive = tempfile::tempfile_in(dir.path())?;
            service::download(&offer, progress, &archive)?;
            archive.sync_all()?;
            Ok(Self {
                dir,
                offer,
                archive,
            })
        }
        #[cfg(windows)]
        {
            let pkg = Self { dir, offer };
            let file = File::create_new(pkg.path())?;
            service::download(&pkg.offer, progress, &file)?;
            file.sync_all()?;
            Ok(pkg)
        }
    }

    fn install(self) -> Result<()> {
        #[cfg(target_os = "linux")]
        {
            use std::io::Seek;
            let mut archive = self.archive;
            archive.rewind()?;
            service::transfer(
                &archive,
                std::io::sink(),
                &self.offer.asset,
                &Progress::default(),
            )?;
            archive.rewind()?;
            let version = self.offer.version.to_string();
            linux::extract(archive, &self.dir.path().join("Voxel"), &version)?;
            linux::install(self.dir, &version)?;
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            let path = self.path();
            ensure!(path.symlink_metadata()?.is_file());
            // FILE_SHARE_READ only, held through CreateProcess.
            let file = File::options().read(true).share_mode(1).open(&path)?;
            service::transfer(
                &file,
                std::io::sink(),
                &self.offer.asset,
                &Progress::default(),
            )?;
            std::process::Command::new(path)
                .current_dir(self.dir.path())
                .arg(format!("/WAITPID={}", std::process::id()))
                .spawn()?;
            let _ = self.dir.keep();
        }
        Ok(())
    }
}

#[cfg(target_os = "linux")]
fn destination() -> Result<PathBuf> {
    Ok(linux::root()?.parent().unwrap().to_owned())
}
#[cfg(windows)]
fn destination() -> Result<PathBuf> {
    let exe = std::env::current_exe()?;
    let folder = exe.parent().unwrap();
    ensure!(folder.join("Uninstall.exe").is_file() && exe.ends_with("Voxel.exe"));
    tempfile::tempdir_in(folder)?;
    Ok(PathBuf::from(
        std::env::var_os("LOCALAPPDATA").ok_or_else(|| anyhow::anyhow!("profile"))?,
    ))
}

enum State {
    Idle,
    Checking,
    Current,
    Failed,
    Cancelled,
    Available(Offer, bool),
    Loading(Offer, Arc<Progress>),
    Ready(Package),
    Confirmed(Package),
}
struct Updates {
    state: State,
    notify: bool,
}
static UPDATES: Mutex<Updates> = Mutex::new(Updates {
    state: State::Idle,
    notify: false,
});

fn check(ctx: &Context, auto: bool) {
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        let state = match service::check() {
            Ok(Some(offer)) => State::Available(offer, destination().is_ok()),
            Ok(None) => State::Current,
            Err(_) => State::Failed,
        };
        let mut u = UPDATES.lock().unwrap();
        u.notify = auto && matches!(state, State::Available(..));
        u.state = state;
        ctx.request_repaint();
    });
}

fn start(ctx: &Context, offer: Offer, progress: Arc<Progress>) {
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        let pkg = Package::prepare(offer, &progress);
        let mut u = UPDATES.lock().unwrap();
        if !matches!(&u.state, State::Loading(_,active) if Arc::ptr_eq(active,&progress)) {
            return;
        }
        u.state = if progress.cancel.load(Ordering::Relaxed) {
            State::Cancelled
        } else if let Ok(pkg) = pkg {
            State::Ready(pkg)
        } else {
            State::Failed
        };
        ctx.request_repaint();
    });
}

pub fn frame(ctx: &Context) {
    let mut u = UPDATES.lock().unwrap();
    if matches!(u.state, State::Idle) {
        u.state = State::Checking;
        check(ctx, true);
    }
    if u.notify
        && let State::Available(offer, _) = &u.state
    {
        let version = offer.version.to_string();
        egui::Window::new(tr("Обновление Voxel", "Voxel update"))
            .open(&mut u.notify)
            .collapsible(false)
            .resizable(false)
            .show(ctx, |ui| {
                ui.label(format!("Voxel {version}"));
                ui.label(tr(
                    "Подробнее в настройках → О программе",
                    "See Settings → About for details",
                ));
                ui.hyperlink_to("GitHub Releases", RELEASES);
            });
    }
}

pub fn about(ui: &mut Ui) {
    let mut u = UPDATES.lock().unwrap();
    u.notify = false;
    if ui
        .add_enabled(
            !matches!(
                u.state,
                State::Checking | State::Loading(..) | State::Confirmed(_)
            ),
            egui::Button::new(tr("Проверить обновления", "Check for updates")),
        )
        .clicked()
    {
        u.state = State::Checking;
        check(ui.ctx(), false);
    }
    match &u.state {
        State::Idle | State::Confirmed(_) => {}
        State::Checking => {
            ui.spinner();
        }
        State::Current => {
            ui.label(tr("Новых версий нет", "Up to date"));
        }
        State::Failed => {
            ui.label(tr("Не удалось получить или проверить обновление. Проверьте сеть, права и свободное место.","Update unavailable or verification failed. Check connectivity, permissions and disk space."));
            ui.hyperlink_to("GitHub Releases", RELEASES);
        }
        State::Cancelled => {
            ui.label(tr("Загрузка отменена", "Download cancelled"));
        }
        State::Available(offer, allowed) => {
            ui.strong(format!("Voxel {}", offer.version));
            egui::ScrollArea::vertical()
                .id_salt("release-notes")
                .max_height(110.)
                .show(ui, |ui| {
                    ui.label(&offer.changes);
                });
            if !allowed {
                ui.label(tr("Требуется ручное обновление", "Manual update required"));
                ui.hyperlink_to("GitHub Releases", RELEASES);
            } else if ui.button(tr("Загрузить", "Download")).clicked() {
                let progress = Arc::new(Progress::default());
                start(ui.ctx(), offer.clone(), progress.clone());
                u.state = State::Loading(offer.clone(), progress);
            }
        }
        State::Loading(offer, p) => {
            ui.add(
                egui::ProgressBar::new(
                    p.bytes.load(Ordering::Relaxed) as f32 / offer.asset.size as f32,
                )
                .show_percentage(),
            );
            ui.ctx().request_repaint_after(Duration::from_millis(150));
            if ui.button(tr("Отменить", "Cancel")).clicked() {
                p.cancel.store(true, Ordering::Relaxed);
                u.state = State::Cancelled;
            }
        }
        State::Ready(pkg) => {
            ui.label(format!(
                "Voxel {} · {}",
                pkg.offer.version,
                tr(
                    "Сохраните работу перед установкой.",
                    "Save your work before installing."
                )
            ));
            if ui
                .button(tr("Завершить Voxel и установить", "Quit Voxel and install"))
                .clicked()
            {
                if let State::Ready(pkg) = std::mem::replace(&mut u.state, State::Idle) {
                    u.state = State::Confirmed(pkg);
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                }
            } else if ui.button(tr("Отменить", "Cancel")).clicked() {
                u.state = State::Cancelled;
            }
        }
    }
}

pub fn finish(result: eframe::Result) -> eframe::Result {
    let state = std::mem::replace(&mut UPDATES.lock().unwrap().state, State::Idle);
    if let State::Loading(_, p) = &state {
        p.cancel.store(true, Ordering::Relaxed);
    }
    result?;
    if let State::Confirmed(pkg) = state
        && let Err(error) = pkg.install()
    {
        eprintln!("Voxel update failed: {error}");
        crate::app_log::event("update.failed", format_args!("installation failed"));
        std::process::exit(1);
    }
    Ok(())
}
