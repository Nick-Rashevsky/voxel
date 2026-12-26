#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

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
#[cfg(all(target_arch = "x86_64", any(windows, target_os = "linux")))]
mod update;
mod vault;
mod volume;
mod volume_engine;
mod volume_gl;
mod volume_wgpu;

use eframe::egui;

use std::{ffi::OsString, path::PathBuf};
#[cfg(not(target_os = "android"))]
use volume_engine::{
    backend::{Api, Session},
    switching::Startup,
};

#[derive(Debug, PartialEq, Eq)]
enum Launch {
    #[cfg(not(target_os = "android"))]
    Benchmark(Vec<OsString>),
    Viewer {
        #[cfg(not(target_os = "android"))]
        startup: Startup,
        #[cfg(not(target_os = "android"))]
        gpu_backend: Option<Api>,
        legacy: bool,
        paths: Vec<PathBuf>,
    },
}

fn parse_launch(args: impl IntoIterator<Item = OsString>) -> Launch {
    let mut args = args.into_iter().peekable();
    #[cfg(not(target_os = "android"))]
    if args.next_if(|arg| arg == "--re2-benchmark").is_some() {
        return Launch::Benchmark(args.collect());
    }
    #[cfg(not(target_os = "android"))]
    let mut startup = Startup::Normal;
    #[cfg(not(target_os = "android"))]
    let mut gpu_backend = None;
    let mut legacy = false;
    let mut paths = Vec::new();
    while let Some(arg) = args.next() {
        if arg == "--" {
            paths.extend(args.map(PathBuf::from));
            break;
        }
        #[cfg(not(target_os = "android"))]
        if paths.is_empty() && arg == "--safe-mode" {
            startup = Startup::Safe;
            continue;
        }
        #[cfg(not(target_os = "android"))]
        if paths.is_empty()
            && let Some(api) = arg
                .to_str()
                .and_then(|arg| arg.strip_prefix("--gpu-backend="))
                .and_then(Api::parse)
        {
            gpu_backend = Some(api);
            continue;
        }
        if paths.is_empty() && arg == "--opengl" {
            legacy = true;
        } else {
            paths.push(PathBuf::from(arg));
        }
    }
    Launch::Viewer {
        #[cfg(not(target_os = "android"))]
        startup,
        #[cfg(not(target_os = "android"))]
        gpu_backend,
        legacy,
        paths,
    }
}

fn main() -> eframe::Result {
    if let Some(arg) = std::env::args_os().nth(1)
        && let Some(expected) = arg.to_str().and_then(|s| s.strip_prefix("--voxel-check="))
    {
        std::process::exit(if expected == i18n::VERSION { 0 } else { 1 });
    }
    let launch = parse_launch(std::env::args_os().skip(1));
    #[cfg(not(target_os = "android"))]
    if let Launch::Benchmark(args) = launch {
        return match volume_wgpu::benchmark::run(args) {
            Ok(()) => Ok(()),
            Err(error) => {
                eprintln!("Voxel benchmark: {error:#}");
                std::process::exit(2)
            }
        };
    }
    let Launch::Viewer {
        #[cfg(not(target_os = "android"))]
        startup,
        #[cfg(not(target_os = "android"))]
        gpu_backend,
        legacy,
        paths,
    } = launch
    else { unreachable!("benchmark handled above") };
    app_log::init("viewer");
    #[cfg(not(target_os = "android"))]
    app_log::event(
        "graphics.standard.startup",
        format_args!("startup={startup:?}"),
    );
    i18n::Language::load().activate();
    let initialized = std::cell::Cell::new(false);
    let run = |renderer,
               paths,
               backends: Option<wgpu::Backends>,
               #[cfg(not(target_os = "android"))] session: Session| {
        use eframe::egui_wgpu::{WgpuConfiguration, WgpuSetup};
        app_log::event(
            "graphics.start",
            format_args!("renderer={renderer:?} backends={backends:?}"),
        );
        let mut wgpu_options = WgpuConfiguration {
            // AutoVsync can pick FifoRelaxed, which may tear when a frame misses vblank.
            present_mode: wgpu::PresentMode::Fifo,
            ..Default::default()
        };
        if let WgpuSetup::CreateNew(setup) = &mut wgpu_options.wgpu_setup {
            if let Some(backends) = backends {
                setup.instance_descriptor.backends = backends;
            }
            let defaults = setup.device_descriptor.clone();
            setup.device_descriptor = std::sync::Arc::new(move |adapter| {
                let mut descriptor = defaults(adapter);
                descriptor.required_limits.max_texture_dimension_3d =
                    adapter.limits().max_texture_dimension_3d.min(2048);
                descriptor.required_features |=
                    adapter.features() & wgpu::Features::TIMESTAMP_QUERY;
                descriptor
            });
        }
        let viewport = egui::ViewportBuilder::default()
            .with_inner_size([1440.0, 900.0])
            .with_min_inner_size([850.0, 540.0]);
        #[cfg(target_os = "linux")]
        let viewport = {
            let viewport = viewport.with_app_id("org.voxeldicom.Viewer.Beta");
            let icon = include_bytes!("../platform/android/res/drawable-nodpi/voxel.png");
            match eframe::icon_data::from_png_bytes(icon) {
                Ok(icon) => viewport.with_icon(icon),
                Err(_) => viewport,
            }
        };
        let options = eframe::NativeOptions {
            renderer,
            wgpu_options,
            viewport,
            ..Default::default()
        };
        let initialized = &initialized;
        eframe::run_native(
            &i18n::window_title(),
            options,
            Box::new(move |cc| {
                #[cfg(not(target_os = "android"))]
                let viewer = { initialized.set(true); app::Viewer::new_desktop(cc, paths, startup, session) };
                #[cfg(target_os = "android")]
                let viewer = app::Viewer::new(cc, paths);
                Ok(Box::new(viewer))
            }),
        )
    };
    #[cfg(not(target_os = "android"))]
    let result = {
        let mut session = Session::resolve(
            Api::load(),
            gpu_backend,
            wgpu::Backends::from_env(),
            startup == Startup::Safe,
        );
        if legacy && startup != Startup::Safe {
            session.mode = "explicit_opengl";
            run(eframe::Renderer::Glow, paths, None, session)
        } else {
            let mut attempts = session.attempts(Api::compiled());
            if !attempts.contains(&Api::Gl) { attempts.push(Api::Gl); }
            let last = attempts.pop().unwrap();
            let renderer = |api| if api == Api::Gl { eframe::Renderer::Glow } else { eframe::Renderer::Wgpu };
            for api in attempts {
                match run(
                    renderer(api),
                    paths.clone(),
                    Some(api.mask()),
                    session,
                ) {
                    Err(error) if !initialized.get() => {
                        app_log::event("graphics.backend.init_failed", format_args!("api={api:?}"));
                        eprintln!("{api:?} initialization: {error}");
                        session.fallback = Some("backend_initialization_failed");
                    }
                    result => {
                        app_log::event("process.stop", format_args!("ok={}", result.is_ok()));
                        return finish(result);
                    }
                }
            }
            run(renderer(last), paths, Some(last.mask()), session)
        }
    };
    #[cfg(target_os = "android")]
    let result = run(
        if legacy {
            eframe::Renderer::Glow
        } else {
            eframe::Renderer::Wgpu
        },
        paths,
        None,
    );

    app_log::event("process.stop", format_args!("ok={}", result.is_ok()));
    finish(result)
}

fn finish(result: eframe::Result) -> eframe::Result {
    #[cfg(all(target_arch = "x86_64", any(windows, target_os = "linux")))]
    let result = update::finish(result);
    result
}

#[cfg(all(test, not(target_os = "android")))]
mod launch_tests {
    use super::*;

    #[test]
    fn parses_safe_mode_and_opengl_without_eating_paths() {
        for options in [["--safe-mode", "--opengl"], ["--opengl", "--safe-mode"]] {
            assert_eq!(
                parse_launch(
                    options
                        .into_iter()
                        .chain(["--", "--opengl", "study.zip"])
                        .map(Into::into)
                ),
                Launch::Viewer {
                    startup: Startup::Safe,
                    gpu_backend: None,
                    legacy: true,
                    paths: vec!["--opengl".into(), "study.zip".into()],
                }
            );
        }
        assert_eq!(
            parse_launch(["--opengl", "folder"].map(Into::into)),
            Launch::Viewer {
                startup: Startup::Normal,
                gpu_backend: None,
                legacy: true,
                paths: vec!["folder".into()],
            }
        );
    }

    #[test]
    fn paths_can_start_with_flags() {
        assert_eq!(
            parse_launch(["--", "--file", "--safe-mode"].map(Into::into)),
            Launch::Viewer {
                startup: Startup::Normal,
                gpu_backend: None,
                legacy: false,
                paths: vec!["--file".into(), "--safe-mode".into()],
            }
        );
        assert_eq!(
            parse_launch(["folder", "--opengl", "--", "--safe-mode"].map(Into::into)),
            Launch::Viewer {
                startup: Startup::Normal,
                gpu_backend: None,
                legacy: false,
                paths: vec!["folder".into(), "--opengl".into(), "--safe-mode".into()],
            }
        );
    }
}
