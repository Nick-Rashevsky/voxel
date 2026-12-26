use serde::{Deserialize, Serialize};
use wgpu::{Backend, Backends};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Api {
    #[default]
    Auto,
    Vulkan,
    Dx12,
    Metal,
    Gl,
}

impl Api {
    pub(crate) fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "auto" => Self::Auto,
            "vulkan" => Self::Vulkan,
            "dx12" => Self::Dx12,
            "gl" | "opengl" => Self::Gl,
            "metal" => Self::Metal,
            _ => return None,
        })
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Auto => crate::i18n::tr("Авто", "Automatic"),
            Self::Vulkan => "Vulkan",
            Self::Dx12 => "DirectX 12",
            Self::Metal => "Metal",
            Self::Gl => "OpenGL",
        }
    }

    pub(crate) fn compiled() -> &'static [Self] {
        #[cfg(windows)]
        return &[Self::Vulkan, Self::Dx12, Self::Gl];
        #[cfg(target_os = "linux")]
        return &[Self::Vulkan, Self::Gl];
        #[cfg(target_os = "macos")]
        return &[Self::Metal];
        #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
        return &[];
    }

    pub(crate) fn mask(self) -> Backends {
        match self {
            Self::Auto => Self::compiled()
                .iter()
                .fold(Backends::empty(), |mask, api| mask | api.mask()),
            Self::Vulkan => Backends::VULKAN,
            Self::Dx12 => Backends::DX12,
            Self::Metal => Backends::METAL,
            Self::Gl => Backends::GL,
        }
    }

    pub(crate) fn from_backend(backend: Backend) -> &'static str {
        match backend {
            Backend::Vulkan => "Vulkan",
            Backend::Dx12 => "DirectX 12",
            Backend::Metal => "Metal",
            Backend::Gl => "OpenGL",
            _ => "Other",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Session {
    pub(crate) saved: Api,
    pub(crate) requested: Api,
    pub(crate) mode: &'static str,
    pub(crate) fallback: Option<&'static str>,
}

impl Default for Session {
    fn default() -> Self {
        Self {
            saved: Api::Auto,
            requested: Api::Auto,
            mode: "automatic",
            fallback: None,
        }
    }
}

impl Session {
    pub(crate) fn resolve(saved: Api, cli: Option<Api>, env: Option<Backends>, safe: bool) -> Self {
        let (requested, mode) = if safe {
            (Api::Auto, "safe_mode")
        } else if let Some(api) = cli {
            (api, "command_line")
        } else if saved != Api::Auto {
            (saved, "settings")
        } else if let Some(mask) = env {
            (
                [Api::Vulkan, Api::Dx12, Api::Metal, Api::Gl]
                    .into_iter()
                    .find(|api| mask.contains(api.mask()))
                    .unwrap_or_default(),
                "environment",
            )
        } else {
            (Api::Auto, "automatic")
        };
        Self {
            saved,
            requested,
            mode,
            fallback: None,
        }
    }

    pub(crate) fn attempts(&mut self, compiled: &[Api]) -> Vec<Api> {
        let mut order = compiled.to_vec();
        if self.requested != Api::Auto {
            if let Some(index) = order.iter().position(|&api| api == self.requested) {
                order.remove(index);
                order.insert(0, self.requested);
            } else {
                self.fallback = Some("requested_backend_not_compiled");
            }
        }
        order
    }

    pub(crate) fn diagnostics(self, saved: Api, active: &str) -> serde_json::Value {
        serde_json::json!({
            "requested_backend": self.requested,
            "saved_backend": saved,
            "active_backend": active,
            "available_backends": Api::compiled(),
            "backend_selection_mode": self.mode,
            "backend_fallback_reason": self.fallback,
            "backend_restart_required": self.saved != saved,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stable_backend_order_and_bounded_fallback() {
        let compiled = [Api::Dx12, Api::Vulkan];
        assert_eq!(Session::default().attempts(&compiled), compiled);
        let mut chosen = Session::resolve(Api::Vulkan, None, None, false);
        assert_eq!(chosen.attempts(&compiled), [Api::Vulkan, Api::Dx12]);
        let mut unsupported = Session::resolve(Api::Auto, Some(Api::Metal), None, false);
        assert_eq!(unsupported.attempts(&compiled), compiled);
        assert_eq!(unsupported.fallback, Some("requested_backend_not_compiled"));
    }

    #[test]
    fn safe_mode_and_cli_precedence() {
        let session = |cli, safe| Session::resolve(Api::Dx12, cli, Some(Backends::VULKAN), safe);
        assert_eq!(session(Some(Api::Metal), true).requested, Api::Auto);
        assert_eq!(session(Some(Api::Auto), false).requested, Api::Auto);
        assert_eq!(session(None, false).requested, Api::Dx12);
        assert_eq!(session(None, true).saved, Api::Dx12);
    }

    #[test]
    fn beta_backend_order_and_persistence() {
        let windows = [Api::Vulkan, Api::Dx12, Api::Gl];
        let linux = [Api::Vulkan, Api::Gl];
        if cfg!(windows) { assert_eq!(Api::compiled(), windows); }
        if cfg!(target_os="linux") { assert_eq!(Api::compiled(), linux); }
        for order in [windows.as_slice(), linux.as_slice()] {
            for saved in order {
                let bytes = serde_json::to_vec(saved).unwrap();
                let mut session = Session::resolve(serde_json::from_slice(&bytes).unwrap(), None, None, false);
                let attempts = session.attempts(order);
                assert_eq!(attempts[0], *saved);
                for api in order { assert_eq!(attempts.iter().filter(|a| *a==api).count(), 1); }
            }
        }
        assert_eq!(serde_json::from_str::<Api>("bad").unwrap_or_default(), Api::Auto);
    }
}
