#![cfg(target_os = "android")]

mod android;
mod app;
mod app_log;
mod catalog;
mod compare;
mod dicom;
mod dimse;
mod disks;
mod export;
mod i18n;
mod image_view;
mod lut;
mod measure;
mod mouse;
mod oblique;
mod pacs;
mod pacs_log;
mod pacs_progress;
mod study;
mod support;
mod theme;
mod touch;
mod vault;
mod volume;
mod volume_engine;
mod volume_gl;
mod volume_wgpu;

use std::path::PathBuf;

fn run(mut options: eframe::NativeOptions, paths: Vec<PathBuf>, legacy: bool) -> eframe::Result {
    use eframe::egui_wgpu::WgpuSetup;
    i18n::Language::load().activate();
    if let WgpuSetup::CreateNew(setup) = &mut options.wgpu_options.wgpu_setup {
        let defaults = setup.device_descriptor.clone();
        setup.device_descriptor = std::sync::Arc::new(move |adapter| {
            let mut descriptor = defaults(adapter);
            descriptor.required_limits.max_texture_dimension_3d =
                adapter.limits().max_texture_dimension_3d.min(2048);
            descriptor
        });
    }
    let attempt = |renderer, paths| {
        eframe::run_native(
            &i18n::window_title(),
            eframe::NativeOptions {
                renderer,
                ..options.clone()
            },
            Box::new(move |cc| Ok(Box::new(app::Viewer::new(cc, paths)))),
        )
    };
    if legacy {
        return attempt(eframe::Renderer::Glow, paths);
    }
    match attempt(eframe::Renderer::Wgpu, paths.clone()) {
        Err(eframe::Error::Wgpu(error)) => {
            eprintln!("wgpu initialization: {error}; trying OpenGL");
            attempt(eframe::Renderer::Glow, paths)
        }
        result => result,
    }
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub fn android_main(app: android_activity::AndroidApp) {
    android::initialize(app.clone());
    app_log::init("viewer");
    if let Err(error) = run(
        eframe::NativeOptions {
            android_app: Some(app),
            ..Default::default()
        },
        Vec::new(),
        false,
    ) {
        app_log::mark("graphics.android.init_failed");
        eprintln!("Voxel Android: {error}");
        android::show_startup_error();
    }
}
