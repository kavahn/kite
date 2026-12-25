//! Which GPU does hardware video encoding (Linux, VA-API).
//!
//! libwebrtc's VA-API encoder opens `/dev/dri/renderD128`, then `renderD129`, and uses the
//! first one where libva starts and can encode H.264. On a PC with an Intel iGPU and a discrete
//! card, renderD128 is usually the iGPU, which is slower and on some drivers crashes mid-encode.
//!
//! libva picks its driver from `LIBVA_DRIVER_NAME` when set. Setting it to the chosen card's
//! driver (say `radeonsi`) makes libva fail cleanly on the other device, so libwebrtc moves on
//! to ours. This has to happen before any thread starts, so `apply` runs first thing in main.

use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq)]
pub struct Gpu {
    /// `renderD128` etc.
    pub node: String,
    pub vendor: u16,
    /// Kernel driver: amdgpu, i915, xe, nouveau, nvidia…
    pub driver: String,
}

impl Gpu {
    pub fn vendor_name(&self) -> &'static str {
        match self.vendor {
            0x1002 => "AMD",
            0x8086 => "Intel",
            0x10de => "NVIDIA",
            _ => "GPU",
        }
    }

    /// Intel GPUs here are almost always the integrated one.
    pub fn integrated(&self) -> bool {
        self.vendor == 0x8086
    }

    pub fn label(&self) -> String {
        let kind = if self.integrated() { "integrated" } else { "graphics card" };
        format!("{} {kind} ({})", self.vendor_name(), self.node)
    }

    /// libva driver that serves this card, if it has one that can encode.
    pub fn va_driver(&self) -> Option<&'static str> {
        match self.driver.as_str() {
            "amdgpu" | "radeon" => Some("radeonsi"),
            "i915" | "xe" => Some("iHD"),
            "nouveau" => Some("nouveau"),
            _ => None, // the proprietary NVIDIA driver has no VA-API encoder (NVENC instead)
        }
    }
}

/// Render nodes libwebrtc will try, in its order.
const TRIED: [&str; 2] = ["renderD128", "renderD129"];

pub fn list() -> Vec<Gpu> {
    let mut out = Vec::new();
    if !cfg!(target_os = "linux") {
        return out;
    }
    let Ok(dir) = std::fs::read_dir("/sys/class/drm") else { return out };
    for e in dir.flatten() {
        let node = e.file_name().to_string_lossy().into_owned();
        if !node.starts_with("renderD") {
            continue;
        }
        let dev = PathBuf::from("/sys/class/drm").join(&node).join("device");
        let vendor = std::fs::read_to_string(dev.join("vendor"))
            .ok()
            .and_then(|v| u16::from_str_radix(v.trim().trim_start_matches("0x"), 16).ok())
            .unwrap_or(0);
        let driver = std::fs::read_link(dev.join("driver"))
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_default();
        out.push(Gpu { node, vendor, driver });
    }
    out.sort_by(|a, b| a.node.cmp(&b.node));
    out
}

/// The GPU `pref` asks for ("auto" or a node name), among those that can encode.
pub fn choose<'a>(gpus: &'a [Gpu], pref: &str) -> Option<&'a Gpu> {
    let usable = |g: &&Gpu| g.va_driver().is_some() && TRIED.contains(&g.node.as_str());
    if pref != "auto"
        && let Some(g) = gpus.iter().filter(usable).find(|g| g.node == pref)
    {
        return Some(g);
    }
    gpus.iter().filter(usable).find(|g| !g.integrated()).or_else(|| gpus.iter().find(usable))
}

/// What to set `LIBVA_DRIVER_NAME` to so libwebrtc lands on `chosen` (None: nothing needed).
pub fn driver_override(gpus: &[Gpu], chosen: &Gpu) -> Option<&'static str> {
    let want = chosen.va_driver()?;
    // Every device libwebrtc tries before ours must fail with our driver.
    let before: Vec<&Gpu> = gpus.iter().filter(|g| TRIED.contains(&g.node.as_str()) && g.node < chosen.node).collect();
    if before.is_empty() {
        return None;
    }
    if before.iter().any(|g| g.va_driver() == Some(want)) {
        return None; // same driver on both: can't steer this way
    }
    Some(want)
}

/// Steer VA-API to the preferred GPU. Must run before any other thread starts.
/// Returns the GPU that will be used, for the log.
pub fn apply(pref: &str) -> Option<Gpu> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    if std::env::var_os("LIBVA_DRIVER_NAME").is_some() {
        return None; // the user chose already
    }
    let gpus = list();
    let chosen = choose(&gpus, pref)?.clone();
    if let Some(driver) = driver_override(&gpus, &chosen) {
        // SAFETY: called at the top of main, before any thread exists.
        unsafe { std::env::set_var("LIBVA_DRIVER_NAME", driver) };
    }
    Some(chosen)
}

/// The encoding GPU preference, read straight from prefs.json (before the UI loads it).
pub fn saved_pref(prefs_json: &[u8]) -> String {
    serde_json::from_slice::<serde_json::Value>(prefs_json)
        .ok()
        .and_then(|v| v.get("video")?.get("encode_gpu")?.as_str().map(String::from))
        .unwrap_or_else(|| "auto".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn g(node: &str, vendor: u16, driver: &str) -> Gpu {
        Gpu { node: node.into(), vendor, driver: driver.into() }
    }

    #[test]
    fn prefers_the_graphics_card_over_the_igpu() {
        let gpus = [g("renderD128", 0x8086, "i915"), g("renderD129", 0x1002, "amdgpu")];
        let c = choose(&gpus, "auto").unwrap();
        assert_eq!(c.node, "renderD129");
        assert_eq!(driver_override(&gpus, c), Some("radeonsi"));
        // Asking for the iGPU needs no override: it's tried first.
        let i = choose(&gpus, "renderD128").unwrap();
        assert_eq!(i.node, "renderD128");
        assert_eq!(driver_override(&gpus, i), None);
    }

    #[test]
    fn single_gpu_needs_nothing() {
        let gpus = [g("renderD128", 0x1002, "amdgpu")];
        let c = choose(&gpus, "auto").unwrap();
        assert_eq!(driver_override(&gpus, c), None);
    }

    #[test]
    fn nvidia_proprietary_is_skipped_for_vaapi() {
        let gpus = [g("renderD128", 0x8086, "i915"), g("renderD129", 0x10de, "nvidia")];
        assert_eq!(choose(&gpus, "auto").unwrap().node, "renderD128");
        assert_eq!(choose(&gpus, "renderD129").unwrap().node, "renderD128");
    }

    #[test]
    fn two_cards_with_the_same_driver_cant_be_steered() {
        let gpus = [g("renderD128", 0x1002, "amdgpu"), g("renderD129", 0x1002, "amdgpu")];
        let c = choose(&gpus, "renderD129").unwrap();
        assert_eq!(driver_override(&gpus, c), None);
    }

    #[test]
    fn reads_the_pref() {
        assert_eq!(saved_pref(br#"{"video":{"encode_gpu":"renderD128"}}"#), "renderD128");
        assert_eq!(saved_pref(b"{}"), "auto");
        assert_eq!(saved_pref(b"not json"), "auto");
    }
}
