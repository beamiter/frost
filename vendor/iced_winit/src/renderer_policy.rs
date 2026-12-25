//! Frost can opt its main daemon into a native X11 software renderer.
//! Never replace an explicitly selected renderer or a hardware adapter.
use std::sync::OnceLock;

static ENABLED: OnceLock<bool> = OnceLock::new();
pub(crate) const PROBE: &str = "tiny-skia-x11-probe";

/// Called once before the main daemon creates any windows. No environment
/// variables are changed or passed to child processes by this policy.
pub fn enable_local_software_fallback() {
    let _ = ENABLED.get_or_init(|| {
        local_display(&std::env::var("DISPLAY").unwrap_or_default())
            && !std::env::vars_os().any(|(key, _)| override_key(&key.to_string_lossy()))
    });
}

fn local_display(display: &str) -> bool {
    let Some(address) = display.strip_prefix(':') else {
        return false;
    };
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    match address.split_once('.') {
        Some((display, screen)) => digits(display) && digits(screen),
        None => digits(address),
    }
}

fn override_key(key: &str) -> bool {
    matches!(
        key,
        "ICED_BACKEND"
            | "DRI_PRIME"
            | "WAYLAND_DISPLAY"
            | "WAYLAND_SOCKET"
            | "LP_NUM_THREADS"
            | "EGL_PLATFORM"
            | "GBM_BACKEND"
    ) || [
        "WGPU_", "LIBGL_", "MESA_", "GALLIUM_", "VK_", "__GL", "__EGL",
    ]
    .iter()
    .any(|prefix| key.starts_with(prefix))
}

pub(crate) fn enabled() -> bool {
    ENABLED.get() == Some(&true)
}

pub(crate) fn llvmpipe(backend: &str, adapter: &str) -> bool {
    backend == "Gl" && (adapter == "llvmpipe" || adapter.starts_with("llvmpipe ("))
}

pub(crate) fn recovery_backend(backend: &str, adapter: &str) -> Option<&'static str> {
    if backend == "tiny-skia" {
        Some(PROBE)
    } else if llvmpipe(backend, adapter) {
        Some("wgpu")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_local_displays_and_software_gl_are_eligible() {
        assert!(!enabled(), "other Iced applications do not opt in");
        for display in [":0", ":101", ":1.0"] {
            assert!(local_display(display));
        }
        for display in ["", ":", ":1.", ":1.2.3", "localhost:10.0", "host:0"] {
            assert!(!local_display(display));
        }
        let cpu = "llvmpipe (LLVM 19.1.7, 256 bits)";
        assert!(llvmpipe("Gl", cpu));
        assert!(!llvmpipe("Vulkan", cpu));
        assert!(!llvmpipe("Gl", "AMD Radeon Graphics"));
        assert!(!llvmpipe("Gl", "llvmpipe-proxy"));
    }

    #[test]
    fn recovery_preserves_the_initial_renderer_and_leaves_hardware_alone() {
        assert_eq!(recovery_backend("tiny-skia", "CPU"), Some(PROBE));
        assert_eq!(recovery_backend("Gl", "llvmpipe"), Some("wgpu"));
        assert_eq!(recovery_backend("Vulkan", "llvmpipe"), None);
        assert_eq!(recovery_backend("Gl", "Intel"), None);
    }

    #[test]
    fn explicit_renderer_choices_are_preserved() {
        for key in [
            "ICED_BACKEND",
            "WGPU_BACKEND",
            "WGPU_ADAPTER_NAME",
            "DRI_PRIME",
            "LIBGL_ALWAYS_SOFTWARE",
            "MESA_LOADER_DRIVER_OVERRIDE",
            "GALLIUM_DRIVER",
            "VK_ICD_FILENAMES",
            "__GLX_VENDOR_LIBRARY_NAME",
            "WAYLAND_DISPLAY",
        ] {
            assert!(override_key(key), "{key}");
        }
        assert!(!override_key("RUST_LOG"));
    }
}
