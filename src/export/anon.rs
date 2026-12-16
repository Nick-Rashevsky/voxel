//! Conservative image-only subset of the DICOM confidentiality profile.
//! Never change pixels or fall back to copying an original on failure.
mod rules;
use super::*;
use dicom_core::{DataElement, PrimitiveValue, Tag, VR, header::Header};
use dicom_object::{FileMetaTableBuilder, mem::InMemDicomObject};
use std::collections::BTreeMap;

enum Action {
    Remove,
    Dummy,
    Empty,
    Remap,
    Recurse,
}

#[derive(Default)]
pub(super) struct Deidentifier {
    uids: BTreeMap<String, String>,
}

impl Deidentifier {
    // One random mapping per export, shared by every nested reference.
    fn remap(&mut self, uid: &str) -> Result<String> {
        let uid = uid.trim_matches([' ', '\0']);
        if uid.is_empty() {
            return Ok(String::new());
        }
        ensure!(
            uid.len() <= 64 && uid.bytes().all(|b| b.is_ascii_digit() || b == b'.'),
            "Invalid UID"
        );
        if let Some(new) = self.uids.get(uid) {
            return Ok(new.clone());
        }
        let mut bytes = [0u8; 16];
        getrandom::fill(&mut bytes).map_err(|_| anyhow::anyhow!("Random source unavailable"))?;
        bytes[6] = (bytes[6] & 15) | 64;
        bytes[8] = (bytes[8] & 63) | 128;
        let new = format!("2.25.{}", u128::from_be_bytes(bytes));
        self.uids.insert(uid.into(), new.clone());
        Ok(new)
    }

    fn clean(&mut self, obj: &mut InMemDicomObject, depth: u8) -> Result<()> {
        ensure!(depth <= 48, "Sequence nesting too deep");
        let fields: Vec<_> = obj.iter().map(|e| (e.tag(), e.vr())).collect();
        for (tag, vr) in fields {
            let Tag(group, element) = tag;
            let number = (u32::from(group) << 16) | u32::from(element);
            if group % 2 == 1
                || element == 0
                || group <= 4
                || (0x5000..=0x50ff).contains(&group)
                || (0x6000..=0x60ff).contains(&group)
                || matches!(group, 0x0400 | 0x4000 | 0xfffa | 0xfffc)
                || matches!(
                    number,
                    0x00081111
                        | 0x00880200
                        | 0x0040a730
                        | 0x00420011
                        | 0x00120064
                        | 0x00120063
                        | 0x00120062
                )
                || vr == VR::UN
            {
                obj.remove_element(tag);
                continue;
            }
            let action = rules::rule(number);
            if matches!(action, Some(Action::Remove)) {
                obj.remove_element(tag);
                continue;
            }
            if vr == VR::SQ {
                if matches!(action, Some(Action::Empty | Action::Dummy)) {
                    obj.remove_element(tag);
                    continue;
                }
                let mut status = Ok(());
                obj.update_value(tag, |value| {
                    if let Some(items) = value.items_mut() {
                        for item in items {
                            if let Err(e) = self.clean(item, depth + 1) {
                                status = Err(e);
                                break;
                            }
                        }
                    } else {
                        status = Err(anyhow::anyhow!("Invalid sequence"));
                    }
                });
                status?;
                continue;
            }
            if matches!(action, Some(Action::Empty)) {
                obj.put(DataElement::new(tag, vr, PrimitiveValue::Empty));
                continue;
            }
            if vr == VR::UI {
                // SOP Class, referenced SOP Class, transfer syntax and coding scheme are technical identifiers.
                if matches!(
                    number,
                    0x00080016
                        | 0x0008001a
                        | 0x0008001b
                        | 0x00081150
                        | 0x0008115a
                        | 0x0008010c
                        | 0x0008010d
                        | 0x00080118
                        | 0x00080117
                        | 0x00083002
                        | 0x04000010
                ) {
                    continue;
                }
                let old = obj.element(tag)?.value().to_multi_str()?;
                let values = old
                    .iter()
                    .map(|v| self.remap(v))
                    .collect::<Result<Vec<_>>>()?;
                obj.put_str(tag, VR::UI, values.join("\\"));
                continue;
            }
            if matches!(action, Some(Action::Remap | Action::Recurse)) {
                anyhow::bail!("Unexpected VR in protected field")
            }
            if matches!(action, Some(Action::Dummy)) {
                let dummy = match vr {
                    VR::DA => "19000101",
                    VR::DT => "19000101000000",
                    VR::TM => "000000",
                    VR::AS => "000Y",
                    VR::PN => "ANON",
                    VR::UR => "urn:anon",
                    VR::LO | VR::SH | VR::CS | VR::ST | VR::AE | VR::UT | VR::UC | VR::LT => "ANON",
                    _ => {
                        obj.remove_element(tag);
                        continue;
                    }
                };
                obj.put_str(tag, vr, dummy);
                continue;
            }
            // Don't retain unknown free text, unstructured comments or retired patient data.
            // Retain technical value representations such as HU, kernel and code meanings.
            if group == 0x0010
                || matches!(
                    vr,
                    VR::PN
                        | VR::DA
                        | VR::DT
                        | VR::TM
                        | VR::AS
                        | VR::AE
                        | VR::ST
                        | VR::LT
                        | VR::UT
                        | VR::UR
                        | VR::UC
                )
                || (matches!(vr, VR::LO | VR::SH)
                    && !matches!(
                        number,
                        0x00080100
                            | 0x00080102
                            | 0x00080103
                            | 0x00080104
                            | 0x00181160
                            | 0x00181210
                            | 0x00281054
                            | 0x00283004
                            | 0x00289145
                            | 0x00541001
                            | 0x00409210
                    ))
            {
                obj.remove_element(tag);
            }
        }
        Ok(())
    }

    pub(super) fn image(&mut self, input: &mut dyn Read, expected: u64) -> Result<Vec<u8>> {
        ensure!(
            expected <= 512 * 1024 * 1024,
            "Instance exceeds de-identification limit"
        );
        let mut stream = input.take(expected + 1);
        let file = dicom::read_object(&mut stream)?;
        std::io::copy(&mut stream, &mut std::io::sink())?;
        ensure!(stream.limit() == 1, "Input changed during export");
        let ts = file.meta().transfer_syntax().to_owned();
        let mut obj = file.into_inner();
        for tag in [Tag(8, 0x16), Tag(8, 0x18), Tag(0x20, 0xd), Tag(0x20, 0xe)] {
            let value = obj.element(tag)?;
            ensure!(
                value.vr() == VR::UI && !value.to_str()?.trim().is_empty(),
                "Missing UID"
            );
        }
        let pixel = Tag(0x7fe0, 0x0010);
        ensure!(
            obj.get(pixel).is_some() && obj.get(Tag(0x0042, 0x0011)).is_none(),
            "Expected an image"
        );
        self.clean(&mut obj, 0)?;
        obj.put_str(Tag(0x10, 0x10), VR::PN, "ANON");
        obj.put_str(Tag(0x10, 0x20), VR::LO, "ANON");
        obj.put_str(Tag(0x12, 0x62), VR::CS, "YES");
        obj.put_str(
            Tag(0x12, 0x63),
            VR::LO,
            "Voxel PS3.15 E metadata only - pixels unchanged",
        );
        let file = obj.with_meta(FileMetaTableBuilder::new().transfer_syntax(ts.clone()))?;
        let mut output = Vec::new();
        file.write_all(&mut output)?;
        let check = dicom::read_object(output.as_slice())?;
        ensure!(
            check.meta().transfer_syntax() == ts
                && check.element(pixel)?.value() == file.element(pixel)?.value(),
            "Pixel verification failed"
        );
        Ok(output)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dicom_core::value::DataSetSequence;
    use dicom_object::DefaultDicomObject;
    fn text(o: &InMemDicomObject, t: Tag) -> String {
        o.element(t).unwrap().to_str().unwrap().trim().to_owned()
    }
    fn verify(original: &DefaultDicomObject, out: &DefaultDicomObject) {
        for t in [
            Tag(8, 0x16),
            Tag(0x20, 0x32),
            Tag(0x20, 0x37),
            Tag(0x28, 0x30),
            Tag(0x28, 0x1052),
            Tag(0x28, 0x1053),
            Tag(0x28, 0x1054),
            Tag(0x7fe0, 0x10),
        ] {
            assert!(
                original.get(t).map(|e| e.value()) == out.get(t).map(|e| e.value()),
                "technical field changed: {t:?}"
            );
        }
        for t in [Tag(8, 0x18), Tag(0x20, 0xd), Tag(0x20, 0xe)] {
            assert!(text(out, t).starts_with("2.25.") && text(original, t) != text(out, t));
        }
        assert_eq!(text(out, Tag(0x12, 0x62)), "YES");
        assert!(!out.iter().any(|e| e.tag().0 % 2 != 0));
        assert!(out.meta().media_storage_sop_instance_uid() == text(out, Tag(8, 0x18)));
    }
    #[test]
    fn both_destinations_strip_nested_identifiers_preserve_links_and_sources() {
        let folder = tempfile::tempdir().unwrap();
        let mut a = dicom::tests::ct(1, 1., 1, "1.2.3.8");
        let b = dicom::tests::ct(2, 2., 2, "1.2.3.8");
        let mut child = InMemDicomObject::new_empty();
        child.put_str(Tag(8, 0x1155), VR::UI, text(&b, Tag(8, 0x18)));
        child.put_str(Tag(8, 0x1150), VR::UI, text(&b, Tag(8, 0x16)));
        child.put_str(Tag(0x0011, 0x1010), VR::LO, "CANARY-E");
        child.put_str(Tag(0x10, 0x10), VR::PN, "CANARY-E");
        a.put(DataElement::new(
            Tag(8, 0x1140),
            VR::SQ,
            DataSetSequence::from(vec![child]),
        ));
        a.put_str(Tag(0x10, 0x10), VR::PN, "CANARY-E");
        a.put_str(Tag(0x10, 0x20), VR::LO, "CANARY-E");
        a.put_str(Tag(0x11, 0x10), VR::LO, "CANARY-E");
        a.put_str(Tag(8, 0x1030), VR::LO, "CANARY-E");
        a.put_str(Tag(0x28, 0x301), VR::CS, "YES");
        let first = folder.path().join("a.dcm");
        let second = folder.path().join("b.dcm");
        a.write_to_file(&first).unwrap();
        b.write_to_file(&second).unwrap();
        let original = fs::read(&first).unwrap();
        let studies = [Study {
            uid: "1.2.3.4.5".into(),
            sources: vec![Source::Local(vec![first.clone(), second].into())],
        }];
        let mut ids = Vec::new();
        for zip in [false, true] {
            let path = folder
                .path()
                .join(if zip { "export.zip" } else { "output" });
            let destination = if zip {
                Destination::Zip(path.clone())
            } else {
                Destination::Folder(path.clone())
            };
            let progress = Progress::for_export(true);
            assert_eq!(run(&studies, destination, &progress).unwrap(), 2);
            let load = |i| {
                let name = format!("ST000001/IM{i:06X}.DCM");
                let data = if zip {
                    let mut z = dicom::open_zip(&path).unwrap();
                    let mut buf = Vec::new();
                    z.by_name(&name).unwrap().read_to_end(&mut buf).unwrap();
                    buf
                } else {
                    fs::read(path.join(name)).unwrap()
                };
                assert!(!data.windows(8).any(|s| s == b"CANARY-E"));
                dicom::read_object(data.as_slice()).unwrap()
            };
            let x = load(1);
            let y = load(2);
            verify(&a, &x);
            verify(&b, &y);
            for t in [Tag(0x20, 0xd), Tag(0x20, 0xe), Tag(0x20, 0x52)] {
                assert_eq!(text(&x, t), text(&y, t))
            }
            assert_eq!(text(&x, Tag(0x28, 0x301)), "YES");
            assert_eq!(
                text(
                    &x.element(Tag(8, 0x1140)).unwrap().items().unwrap()[0],
                    Tag(8, 0x1155)
                ),
                text(&y, Tag(8, 0x18))
            );
            ids.push(text(&x, Tag(0x20, 0xd)));
            assert_eq!(fs::read(&first).unwrap(), original);
        }
        assert_ne!(ids[0], ids[1]);
    }
    #[test]
    fn damaged_data_never_falls_back_to_copy() {
        let mut deid = Deidentifier::default();
        assert!(deid.image(&mut &b"bad"[..], 3).is_err());
    }
    #[test]
    #[ignore = "requires local de-identified reference ZIP"]
    fn check_anonymous_volume() {
        let path = PathBuf::from(std::env::var_os("VOXEL_ANON_ZIP").unwrap());
        let mut zip = dicom::open_zip(&path).unwrap();
        let mut deid = Deidentifier::default();
        let mut count = 0;
        for i in 0..zip.len() {
            let mut input = zip.by_index(i).unwrap();
            let mut bytes = Vec::new();
            input.read_to_end(&mut bytes).unwrap();
            let Ok(file) = dicom::read_object(bytes.as_slice()) else {
                continue;
            };
            if file.get(Tag(0x7fe0, 0x10)).is_none() {
                continue;
            }
            let clean = deid
                .image(&mut bytes.as_slice(), bytes.len() as u64)
                .unwrap();
            let output = dicom::read_object(clean.as_slice()).unwrap();
            verify(&file, &output);
            count += 1;
        }
        assert!(count >= 200);
        println!("Verified {count} image objects");
    }
}
