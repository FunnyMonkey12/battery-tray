//! Tray icon: battery filled and colored by level, with a bolt while charging.
//! Written as SVG files to a runtime dir that is passed to the tray host as
//! IconThemePath, so Plasma renders them itself.

use std::fs;
use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;

const BOLT: &str = "M8.2 3 4.6 8.6h2.3L6 13l4.2-6H7.8z";
// Width of the full battery fill
const FILL_WIDTH: f32 = 10.0;

const GREEN: (u8, u8, u8) = (0x44, 0xd6, 0x2c);
const YELLOW: (u8, u8, u8) = (0xf5, 0xc5, 0x18);
const RED: (u8, u8, u8) = (0xe5, 0x20, 0x20);
const GREY: (u8, u8, u8) = (0x88, 0x88, 0x88);

fn lerp(a: (u8, u8, u8), b: (u8, u8, u8), t: f32) -> (u8, u8, u8) {
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    (m(a.0, b.0), m(a.1, b.1), m(a.2, b.2))
}

/// 30 % and above green, 20 % yellow, 10 % and below red; blended in between.
fn color(percent: Option<u8>) -> (u8, u8, u8) {
    let Some(p) = percent else { return GREY };
    let p = p as f32;
    if p >= 30.0 {
        GREEN
    } else if p >= 20.0 {
        lerp(YELLOW, GREEN, (p - 20.0) / 10.0)
    } else if p > 10.0 {
        lerp(RED, YELLOW, (p - 10.0) / 10.0)
    } else {
        RED
    }
}

fn svg(percent: Option<u8>, charging: bool) -> String {
    let (r, g, b) = color(percent);
    let width = FILL_WIDTH * f32::from(percent.unwrap_or(0).min(100)) / 100.0;
    let bolt = if charging {
        format!(r##"<path d="{BOLT}" fill="#ffd400" stroke="#000" stroke-width="0.6" stroke-linejoin="round"/>"##)
    } else {
        String::new()
    };
    format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16"><g fill="#{r:02x}{g:02x}{b:02x}"><rect x="1" y="4.5" width="12" height="7" rx="1.8" fill="none" stroke="#{r:02x}{g:02x}{b:02x}"/><rect x="2" y="5.5" width="{width:.1}" height="5" rx="0.8"/><rect x="14" y="6.5" width="1.2" height="3" rx="0.6"/></g>{bolt}</svg>"##
    )
}

pub struct IconWriter {
    dir: PathBuf,
    current: Option<String>,
}

impl IconWriter {
    pub fn new() -> Result<Self, String> {
        let base = std::env::var_os("XDG_RUNTIME_DIR").ok_or("XDG_RUNTIME_DIR nicht gesetzt")?;
        let dir = PathBuf::from(base).join(env!("CARGO_PKG_NAME"));
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)
            .map_err(|e| format!("{}: {e}", dir.display()))?;
        // Drop icons left over from an earlier run
        for e in fs::read_dir(&dir).map_err(|e| e.to_string())?.flatten() {
            if e.path().extension().is_some_and(|x| x == "svg") {
                let _ = fs::remove_file(e.path());
            }
        }
        Ok(Self { dir, current: None })
    }

    pub fn dir(&self) -> String {
        self.dir.to_string_lossy().into_owned()
    }

    /// Writes the icon for this state if it changed; returns the new icon name.
    pub fn update(&mut self, percent: Option<u8>, charging: bool) -> Result<Option<String>, String> {
        let level = percent.map_or("none".into(), |p| p.to_string());
        // Not "battery-…": the host could fall back to the theme's battery icons
        let name = format!("akku-{level}{}", if charging { "-charging" } else { "" });
        if self.current.as_deref() == Some(name.as_str()) {
            return Ok(None);
        }

        let svg = svg(percent, charging);
        let path = self.dir.join(format!("{name}.svg"));
        fs::write(&path, svg).map_err(|e| format!("{}: {e}", path.display()))?;

        // The new file is in place, so the old one can go
        if let Some(old) = self.current.replace(name.clone()) {
            let _ = fs::remove_file(self.dir.join(format!("{old}.svg")));
        }
        Ok(Some(name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colors() {
        assert_eq!(color(Some(100)), GREEN);
        assert_eq!(color(Some(30)), GREEN);
        assert_eq!(color(Some(20)), YELLOW);
        assert_eq!(color(Some(10)), RED);
        assert_eq!(color(Some(3)), RED);
        assert_eq!(color(None), GREY);
    }
}
