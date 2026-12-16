use android_activity::AndroidApp;
use anyhow::{Context, Result, bail};
use jni::{
    Env, JavaVM, jni_sig, jni_str,
    objects::{JByteArray, JObject, JString, JValue},
};
use std::{fs, path::PathBuf, sync::Mutex};

static ACTIVITY: Mutex<Option<AndroidApp>> = Mutex::new(None);

pub fn initialize(app: AndroidApp) {
    if let Some(path) = app.internal_data_path() {
        let cache = path.join("voxel-temp");
        if fs::create_dir_all(&cache).is_ok() {
            let _ = tempfile::env::override_temp_dir(&cache);
        }
    }
    *ACTIVITY.lock().unwrap() = Some(app);
}

pub fn config_directory() -> Option<PathBuf> {
    ACTIVITY
        .lock()
        .ok()?
        .as_ref()?
        .internal_data_path()
        .map(|path| path.join("voxel-config"))
}

pub fn themes_directory() -> Option<PathBuf> {
    ACTIVITY
        .lock()
        .ok()?
        .as_ref()?
        .internal_data_path()
        .map(|path| path.join("themes"))
}

fn with_activity<T>(f: impl FnOnce(&mut Env<'_>, JObject<'_>) -> Result<T>) -> Result<T> {
    let app = ACTIVITY
        .lock()
        .unwrap()
        .clone()
        .context("Android activity unavailable")?;
    // AndroidApp owns these JNI handles for the duration of the call.
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) };
    vm.attach_current_thread(|env| {
        let activity = unsafe { JObject::from_raw(env, app.activity_as_ptr().cast()) };
        f(env, activity)
    })
}

pub fn pick(mode: i32) -> Result<()> {
    with_activity(|env, activity| {
        env.call_method(
            &activity,
            jni_str!("launchDicomPicker"),
            jni_sig!((mode: i32) -> ()),
            &[JValue::Int(mode)],
        )?;
        Ok(())
    })
}

pub enum Pick {
    Pending,
    Cancelled,
    Folder(PathBuf),
}

pub fn poll_picker() -> Result<Pick> {
    with_activity(|env, activity| {
        let result = env
            .call_method(
                &activity,
                jni_str!("takeDicomImport"),
                jni_sig!(() -> JString),
                &[],
            )?
            .l()?;
        if result.is_null() {
            return Ok(Pick::Pending);
        }
        let result = env.cast_local::<JString>(result)?.try_to_string(env)?;
        match result.as_str() {
            "" => Ok(Pick::Cancelled),
            "!" => bail!("Android file import"),
            path => Ok(Pick::Folder(path.into())),
        }
    })
}

pub fn show_startup_error() {
    let _ = with_activity(|env, activity| {
        env.call_method(
            &activity,
            jni_str!("showGraphicsError"),
            jni_sig!(() -> ()),
            &[],
        )?;
        Ok(())
    });
}

pub fn pick_theme() -> Result<()> {
    with_activity(|env, activity| {
        env.call_method(
            &activity,
            jni_str!("launchThemeImport"),
            jni_sig!("(I)V"),
            &[JValue::Int(crate::theme::MAX_BYTES as i32)],
        )?;
        Ok(())
    })
}

pub fn export_theme(name: String, bytes: &[u8]) -> Result<()> {
    with_activity(|env, activity| {
        let name = env.new_string(name)?;
        let bytes = env.byte_array_from_slice(bytes)?;
        env.call_method(
            &activity,
            jni_str!("launchThemeExport"),
            jni_sig!("(Ljava/lang/String;[B)V"),
            &[
                JValue::Object(name.as_ref()),
                JValue::Object(bytes.as_ref()),
            ],
        )?;
        Ok(())
    })
}

pub enum ThemeDocument {
    Pending,
    Cancelled,
    Imported(Vec<u8>),
    Exported,
    TooLarge,
}

pub fn poll_theme() -> Result<ThemeDocument> {
    with_activity(|env, activity| {
        let result = env
            .call_method(
                &activity,
                jni_str!("takeThemeDocument"),
                jni_sig!("()[B"),
                &[],
            )?
            .l()?;
        if result.is_null() {
            return Ok(ThemeDocument::Pending);
        }
        let array = env.cast_local::<JByteArray>(result)?;
        if array.len(env)? > crate::theme::MAX_BYTES + 1 {
            return Ok(ThemeDocument::TooLarge);
        }
        let mut bytes = env.convert_byte_array(&array)?;
        match bytes.first() {
            Some(0) => Ok(ThemeDocument::Cancelled),
            Some(1) => {
                bytes.remove(0);
                Ok(ThemeDocument::Imported(bytes))
            }
            Some(2) => Ok(ThemeDocument::TooLarge),
            Some(4) => Ok(ThemeDocument::Exported),
            _ => bail!("Android theme document"),
        }
    })
}
