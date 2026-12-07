//! Adaptive viewport, DPR (device pixel ratio), and mobile/desktop auto-sizing.
//!
//! Computes the exact logical CSS resolution and cell-aligned render resolution
//! from terminal dimensions (`TIOCGWINSZ`) and live Rex client metadata (iOS/iPhone
//! 3x Retina, macOS 2x Retina, or 1x desktop), so websites automatically switch
//! to mobile layout on phones and desktop layout on laptops/monitors.

use std::process::Command;

use crate::tty::TtySize;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientFormFactor {
    Mobile,
    Tablet,
    Desktop,
    Unknown,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ClientHint {
    pub platform: String,
    pub label: String,
    pub form_factor: ClientFormFactor,
}

impl Default for ClientHint {
    fn default() -> Self {
        Self {
            platform: String::new(),
            label: String::new(),
            form_factor: ClientFormFactor::Unknown,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ViewportSpec {
    /// Physical pane pixel size reported by the terminal (`TIOCGWINSZ`).
    pub pane_w: usize,
    pub pane_h: usize,
    pub cols: u16,
    pub rows: u16,
    /// Detected (or overridden) display DPR of the active viewing device (e.g. 3.0 on iPhone, 2.0 on MacBook, 1.0 on 1x).
    pub target_dpr: f32,
    /// Fixed DPR the GUI app was launched with (e.g. 2.0 on HiDPI / auto).
    pub launch_dpr: f32,
    /// Exact cell-aligned pixel dimensions of the X11/macOS window & captured RGBA buffer.
    pub render_w: usize,
    pub render_h: usize,
    /// Exact integer render pixels per terminal cell (`render_w == cols * render_cell_w`, `render_h == rows * render_cell_h`).
    pub render_cell_w: usize,
    pub render_cell_h: usize,
    /// Logical CSS / UI points (`render_w / launch_dpr`, `render_h / launch_dpr`).
    pub logical_w: u32,
    pub logical_h: u32,
    /// True when Kitty graphics must specify `c=cols,r=rows` because `render_w != pane_w` or `render_h != pane_h` or `width_px == 0`.
    pub use_cell_fit: bool,
    pub form_factor: ClientFormFactor,
}

impl ViewportSpec {
    /// Maps a terminal SGR pixel mouse coordinate `(term_x, term_y)` in `0..pane_w, 0..pane_h`
    /// into backend window pixel coordinates `0..render_w, 0..render_h`.
    pub fn map_terminal_to_render(&self, term_x: i32, term_y: i32) -> (i32, i32) {
        if self.pane_w == 0 || self.pane_h == 0 {
            return (term_x, term_y);
        }
        if self.render_w == self.pane_w && self.render_h == self.pane_h {
            return (term_x, term_y);
        }
        let rx = ((term_x as f64) * (self.render_w as f64) / (self.pane_w as f64)).round() as i32;
        let ry = ((term_y as f64) * (self.render_h as f64) / (self.pane_h as f64)).round() as i32;
        (
            rx.clamp(0, (self.render_w as i32).saturating_sub(1)),
            ry.clamp(0, (self.render_h as i32).saturating_sub(1)),
        )
    }
}

/// Computes the ideal `ViewportSpec` for a terminal size, active client hint, and DPR settings.
pub fn compute_viewport(
    size: TtySize,
    client: &ClientHint,
    launch_dpr: f32,
    dpr_override: Option<f32>,
    force_mobile: bool,
    max_canvas_w: usize,
    max_canvas_h: usize,
) -> ViewportSpec {
    let cols = size.cols.max(1);
    let rows = size.rows.max(1);
    let has_exact_px = size.width_px > 0 && size.height_px > 0;
    let (pane_w, pane_h) = size.effective_pixels();
    let cell_w = size.cell_width();
    let cell_h = size.cell_height();

    let target_dpr = if let Some(d) = dpr_override {
        d.clamp(0.5, 4.0)
    } else if force_mobile {
        if cell_h >= 36 {
            3.0
        } else if cell_h >= 24 {
            2.0
        } else {
            1.5
        }
    } else {
        infer_target_dpr(cell_w, cell_h, client)
    };

    let form_factor = if force_mobile {
        ClientFormFactor::Mobile
    } else if client.form_factor != ClientFormFactor::Unknown {
        client.form_factor
    } else {
        let est_logical_w = (pane_w as f32) / target_dpr;
        if est_logical_w <= 500.0 {
            ClientFormFactor::Mobile
        } else if est_logical_w <= 900.0 {
            ClientFormFactor::Tablet
        } else {
            ClientFormFactor::Desktop
        }
    };

    // Scale ratio from physical terminal pixels to backend render pixels so that:
    //   logical_px = render_px / launch_dpr ≈ pane_px / target_dpr
    let ratio = launch_dpr / target_dpr;

    // If ratio is ~1.0 and terminal reports exact pixels, stay 1:1 pixel-perfect!
    let (render_cell_w, render_cell_h, render_w, render_h, use_cell_fit) =
        if has_exact_px && (ratio - 1.0).abs() < 0.05 && pane_w <= max_canvas_w && pane_h <= max_canvas_h {
            (cell_w, cell_h, pane_w, pane_h, false)
        } else {
            // Choose integer pixels-per-cell so every terminal cell maps cleanly to an
            // exact integer tile rectangle with zero subpixel seams!
            let mut rcw = ((cell_w as f32) * ratio).round().max(4.0) as usize;
            let mut rch = ((cell_h as f32) * ratio).round().max(8.0) as usize;

            // Clamp to canvas limits while preserving cell alignment
            let max_rcw = (max_canvas_w / cols as usize).max(4);
            let max_rch = (max_canvas_h / rows as usize).max(8);
            if rcw > max_rcw || rch > max_rch {
                let clamp_k = (max_rcw as f32 / rcw as f32).min(max_rch as f32 / rch as f32);
                rcw = ((rcw as f32) * clamp_k).floor().max(4.0) as usize;
                rch = ((rch as f32) * clamp_k).floor().max(8.0) as usize;
            }

            let rw = (cols as usize) * rcw;
            let rh = (rows as usize) * rch;
            let need_fit = !has_exact_px || rw != pane_w || rh != pane_h;
            (rcw, rch, rw, rh, need_fit)
        };

    let logical_w = ((render_w as f32) / launch_dpr).round().max(1.0) as u32;
    let logical_h = ((render_h as f32) / launch_dpr).round().max(1.0) as u32;

    ViewportSpec {
        pane_w,
        pane_h,
        cols,
        rows,
        target_dpr,
        launch_dpr,
        render_w,
        render_h,
        render_cell_w,
        render_cell_h,
        logical_w,
        logical_h,
        use_cell_fit,
        form_factor,
    }
}

/// Chooses the fixed launch DPR for the GUI app at startup.
/// Using `2.0` by default on HiDPI/auto gives 1:1 native Retina on 2x MacBooks,
/// crisp 2x (~375px CSS) mobile rendering on 3x iPhones, and supersampled 2x on 1x monitors.
pub fn choose_launch_dpr(
    size: TtySize,
    client: &ClientHint,
    dpr_override: Option<f32>,
    force_mobile: bool,
) -> f32 {
    if let Some(d) = dpr_override {
        return d.clamp(1.0, 3.0);
    }
    if force_mobile {
        return 2.0;
    }
    let target = infer_target_dpr(size.cell_width(), size.cell_height(), client);
    if target >= 1.5 {
        2.0
    } else if std::env::var_os("REX_BLOCK").is_some() {
        // Inside Rex, a pane started at default 80x24 (8x16) before a MacBook/iPhone attaches
        // will immediately resize to a 2x/3x Retina client! Launch at 2x so it's always HiDPI-ready.
        2.0
    } else {
        1.0
    }
}

pub fn infer_target_dpr(_cell_w: usize, cell_h: usize, client: &ClientHint) -> f32 {
    match client.platform.as_str() {
        "ios" => {
            if client.form_factor == ClientFormFactor::Tablet {
                2.0
            } else if cell_h >= 34 || cell_h == 0 {
                3.0
            } else {
                2.0
            }
        }
        "macos" => {
            if cell_h >= 24 || cell_h == 0 {
                2.0
            } else {
                1.0
            }
        }
        _ => {
            if cell_h >= 40 {
                3.0
            } else if cell_h >= 24 {
                2.0
            } else {
                1.0
            }
        }
    }
}

/// Queries Rex for the active client currently sizing `$REX_BLOCK`.
/// Runs only at startup and on resize (never in the frame loop).
pub fn query_rex_client_hint(size: TtySize) -> ClientHint {
    let Ok(block) = std::env::var("REX_BLOCK") else {
        return ClientHint::default();
    };
    if block.is_empty() {
        return ClientHint::default();
    }

    let size_out = Command::new("rex")
        .args(["block", "call", "-b", &block, "size", "{}"])
        .output();
    let Ok(size_out) = size_out else {
        return ClientHint::default();
    };
    if !size_out.status.success() {
        return ClientHint::default();
    }
    let Ok(size_json) = serde_json::from_slice::<serde_json::Value>(&size_out.stdout) else {
        return ClientHint::default();
    };

    // Find which client_id owns or requested the current (cols, rows)
    let mut target_client_id: Option<String> = size_json["owner"].as_str().map(|s| s.to_string());
    if target_client_id.is_none() {
        if let Some(desired) = size_json["desired"].as_array() {
            // Prefer a desired entry matching current (cols, rows)
            for d in desired {
                let dc = d["columns"].as_u64().unwrap_or(0) as u16;
                let dr = d["rows"].as_u64().unwrap_or(0) as u16;
                if dc == size.cols && dr == size.rows {
                    if let Some(cid) = d["client_id"].as_str() {
                        target_client_id = Some(cid.to_string());
                        break;
                    }
                }
            }
            // Fallback to most recently updated desired entry
            if target_client_id.is_none() {
                let latest = desired
                    .iter()
                    .max_by_key(|d| d["updated_at"].as_str().unwrap_or(""));
                if let Some(cid) = latest.and_then(|d| d["client_id"].as_str()) {
                    target_client_id = Some(cid.to_string());
                }
            }
        }
    }

    let clients_out = Command::new("rex")
        .args(["client", "ls", "--json"])
        .output();
    let Ok(clients_out) = clients_out else {
        return ClientHint::default();
    };
    if !clients_out.status.success() {
        return ClientHint::default();
    }
    let Ok(clients_json) = serde_json::from_slice::<serde_json::Value>(&clients_out.stdout) else {
        return ClientHint::default();
    };
    let Some(clients) = clients_json["clients"].as_array() else {
        return ClientHint::default();
    };

    // Match the sizing client, or if none reported yet, check if there's a single connected app client
    let matched = if let Some(ref cid) = target_client_id {
        clients
            .iter()
            .find(|c| c["client_id"].as_str() == Some(cid.as_str()))
    } else {
        let app_clients: Vec<_> = clients
            .iter()
            .filter(|c| c["info"]["kind"].as_str() == Some("app"))
            .collect();
        if app_clients.len() == 1 {
            Some(app_clients[0])
        } else {
            None
        }
    };

    let Some(client) = matched else {
        return ClientHint::default();
    };

    let platform = client["info"]["platform"]
        .as_str()
        .unwrap_or("")
        .to_lowercase();
    let label = client["info"]["label"]
        .as_str()
        .unwrap_or("")
        .to_string();
    let label_low = label.to_lowercase();

    let form_factor = if platform == "ios" {
        if label_low.contains("ipad") {
            ClientFormFactor::Tablet
        } else {
            ClientFormFactor::Mobile
        }
    } else if platform == "macos" || platform == "linux" || platform == "windows" {
        ClientFormFactor::Desktop
    } else {
        ClientFormFactor::Unknown
    };

    ClientHint {
        platform,
        label,
        form_factor,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iphone_3x_produces_mobile_logical_viewport() {
        // Real iPhone Rex dimensions: 49x45 cells, 23x45 px/cell = 1127x2025 px
        let sz = TtySize {
            cols: 49,
            rows: 45,
            width_px: 49 * 23,
            height_px: 45 * 45,
        };
        let client = ClientHint {
            platform: "ios".into(),
            label: "iPhone".into(),
            form_factor: ClientFormFactor::Mobile,
        };
        let vp = compute_viewport(sz, &client, 2.0, None, false, 3840, 2160);
        assert_eq!(vp.target_dpr, 3.0);
        assert_eq!(vp.form_factor, ClientFormFactor::Mobile);
        assert!(vp.use_cell_fit);
        // Logical width should be ~368-376 CSS px (iPhone mobile!)
        assert!(vp.logical_w >= 350 && vp.logical_w <= 400, "got logical_w={}", vp.logical_w);
        assert!(vp.logical_h >= 640 && vp.logical_h <= 700, "got logical_h={}", vp.logical_h);
        // Render size must be an exact multiple of cols & rows
        assert_eq!(vp.render_w, (vp.cols as usize) * vp.render_cell_w);
        assert_eq!(vp.render_h, (vp.rows as usize) * vp.render_cell_h);
        // Center tap maps accurately
        let (mx, my) = vp.map_terminal_to_render(563, 1012);
        assert!((mx - (vp.render_w as i32 / 2)).abs() <= 2);
        assert!((my - (vp.render_h as i32 / 2)).abs() <= 2);
    }

    #[test]
    fn macbook_2x_is_pixel_perfect_1_to_1() {
        let sz = TtySize {
            cols: 120,
            rows: 40,
            width_px: 120 * 18,
            height_px: 40 * 36,
        };
        let client = ClientHint {
            platform: "macos".into(),
            label: "Harry's MacBook Pro".into(),
            form_factor: ClientFormFactor::Desktop,
        };
        let vp = compute_viewport(sz, &client, 2.0, None, false, 3840, 2160);
        assert_eq!(vp.target_dpr, 2.0);
        assert!(!vp.use_cell_fit);
        assert_eq!(vp.render_w, 2160);
        assert_eq!(vp.render_h, 1440);
        assert_eq!(vp.logical_w, 1080);
        assert_eq!(vp.logical_h, 720);
    }

    #[test]
    fn narrow_macbook_split_triggers_mobile_width() {
        let sz = TtySize {
            cols: 42,
            rows: 40,
            width_px: 42 * 18,
            height_px: 40 * 36,
        };
        let client = ClientHint {
            platform: "macos".into(),
            label: "Harry's MacBook Pro".into(),
            form_factor: ClientFormFactor::Desktop,
        };
        let vp = compute_viewport(sz, &client, 2.0, None, false, 3840, 2160);
        assert_eq!(vp.logical_w, 378);
        assert_eq!(vp.render_w, 756);
    }
}
