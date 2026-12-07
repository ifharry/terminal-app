//! High-performance 60-120fps Kitty Graphics Protocol renderer.
//!
//! Zero-copy / SIMD architecture:
//! - Accepts native BGRA/BGRX frames directly from Xvfb MIT-SHM or macOS ScreenCaptureKit
//! - Hardware SIMD (AVX2 on x86_64, NEON on Apple Silicon) 64-byte tight dirty-box diff
//! - Direct zero-copy SIMD BGRA->RGBA swizzle straight into POSIX `/dev/shm` (`t=s`)
//! - Ping-pong buffer swap on full frames (zero `prev` memcpy!)
//! - 3-tier adaptive upload:
//!   1. 1..6 localized dirty tiles -> cell-aligned tile overlays (`z=1`)
//!   2. Single dirty viewport strip (<75% area, e.g. Chrome scrolling below static toolbar!)
//!      -> 1 cell-aligned viewport overlay (`id=2, z=1`)
//!   3. Large update (>=75% area) -> 1 full-frame upload (`id=1, z=0`)
//! - Direct remote/SSH mode (`t=d,f=24,o=z`): strips unused alpha (25% smaller!) + zlib fast

use std::collections::HashSet;
use std::io::Write;
use std::time::Instant;

use base64::Engine as _;
use flate2::write::ZlibEncoder;
use flate2::Compression;

use crate::simd;
use crate::tty::{KittyTransport, Tty};

const SYNC_BEGIN: &[u8] = b"\x1b[?2026h";
const SYNC_END: &[u8] = b"\x1b[?2026l";
const COALESCE_TILE_THRESHOLD: usize = 6;
const CHUNK_SIZE: usize = 4096;
const STRIP_OVERLAY_ID: u32 = 2;
const FIRST_TILE_ID: u32 = 3;

#[derive(Debug, Default, Clone)]
pub struct RenderStats {
    pub frames_seen: u64,
    pub frames_drawn: u64,
    pub full_frames: u64,
    pub strip_frames: u64,
    pub tile_frames: u64,
    pub uploads: u64,
    pub bytes_sent: u64,
    pub total_render_ms: f64,
}

pub struct KittyRenderer {
    transport: KittyTransport,
    cell_w: usize,
    cell_h: usize,
    tile_w: usize,
    tile_h: usize,
    frame_w: usize,
    frame_h: usize,
    pane_w: usize,
    pane_h: usize,
    pane_cols: u16,
    pane_rows: u16,
    use_cell_fit: bool,
    prev_bgra: Vec<u8>,
    needs_full: bool,
    active_overlay_ids: HashSet<u32>,
    shm_counter: u64,
    pid_prefix: String,
    rgb_scratch: Vec<u8>,
    compress_scratch: Vec<u8>,
    b64_scratch: String,
    out_scratch: Vec<u8>,
    pub stats: RenderStats,
}

impl KittyRenderer {
    pub fn new(transport: KittyTransport) -> Self {
        Self {
            transport,
            cell_w: 8,
            cell_h: 16,
            tile_w: 256,
            tile_h: 144,
            frame_w: 0,
            frame_h: 0,
            pane_w: 1,
            pane_h: 1,
            pane_cols: 80,
            pane_rows: 24,
            use_cell_fit: false,
            prev_bgra: Vec::new(),
            needs_full: true,
            active_overlay_ids: HashSet::new(),
            shm_counter: 0,
            pid_prefix: format!("/tapp{}_", std::process::id()),
            rgb_scratch: Vec::new(),
            compress_scratch: Vec::new(),
            b64_scratch: String::new(),
            out_scratch: Vec::with_capacity(65536),
            stats: RenderStats::default(),
        }
    }

    #[allow(dead_code)]
    pub fn transport(&self) -> KittyTransport {
        self.transport
    }

    pub fn reset(
        &mut self,
        tty: &Tty,
        cell_w: usize,
        cell_h: usize,
        pane_w: usize,
        pane_h: usize,
        pane_cols: u16,
        pane_rows: u16,
        use_cell_fit: bool,
    ) {
        self.pane_w = pane_w.max(1);
        self.pane_h = pane_h.max(1);
        self.pane_cols = pane_cols.max(1);
        self.pane_rows = pane_rows.max(1);
        self.use_cell_fit = use_cell_fit;
        self.needs_full = true;
        self.prev_bgra.clear();

        let cw = cell_w.max(1);
        let ch = cell_h.max(1);
        if cw != self.cell_w || ch != self.cell_h || self.frame_w != pane_w || self.frame_h != pane_h {
            self.cell_w = cw;
            self.cell_h = ch;
            self.tile_w = cw * (256 / cw).max(1);
            self.tile_h = ch * (144 / ch).max(1);
            self.frame_w = 0;
            self.frame_h = 0;
            self.active_overlay_ids.clear();
            tty.write_str("\x1b_Ga=d,d=A,q=2\x1b\\\x1b[2J");
        }
    }

    /// Renders a native BGRA/BGRX frame (stride = `width * 4`).
    /// Takes `&mut Vec<u8>` so full-frame updates can zero-copy ping-pong swap with `prev_bgra`!
    pub fn render_bgra(&mut self, tty: &Tty, bgra: &mut Vec<u8>, width: usize, height: usize) {
        let started = Instant::now();
        self.stats.frames_seen += 1;

        let w = width.min(self.pane_w);
        let h = height.min(self.pane_h);
        if w == 0 || h == 0 || bgra.len() < height * width * 4 {
            return;
        }

        let stride = width * 4;
        let tight_len = w * h * 4;
        if w != self.frame_w || h != self.frame_h || self.prev_bgra.len() != tight_len {
            self.frame_w = w;
            self.frame_h = h;
            self.prev_bgra.resize(tight_len, 0);
            self.needs_full = true;
        }

        if self.needs_full {
            self.needs_full = false;
            self.send_full_frame(tty, bgra, stride, w, h);
            self.retain_full_frame(bgra, stride, w, h);
            self.stats.total_render_ms += started.elapsed().as_secs_f64() * 1000.0;
            return;
        }

        // Hardware SIMD tight dirty bounding box scan
        let Some((x0, y0, x1, y1)) =
            simd::find_dirty_box(bgra, stride, &self.prev_bgra, w * 4, 0, 0, w, h)
        else {
            self.stats.total_render_ms += started.elapsed().as_secs_f64() * 1000.0;
            return;
        };

        let cols = (w + self.tile_w - 1) / self.tile_w;
        let rows = (h + self.tile_h - 1) / self.tile_h;
        let tx0 = x0 / self.tile_w;
        let tx1 = ((x1 - 1) / self.tile_w).min(cols - 1);
        let ty0 = y0 / self.tile_h;
        let ty1 = ((y1 - 1) / self.tile_h).min(rows - 1);

        let box_area = (x1 - x0) * (y1 - y0);
        let span_tiles = (tx1 - tx0 + 1) * (ty1 - ty0 + 1);

        if span_tiles > COALESCE_TILE_THRESHOLD * 2 || box_area * 3 > w * h {
            self.send_coalesced_or_full(tty, bgra, stride, w, h, x0, y0, x1, y1);
            self.stats.total_render_ms += started.elapsed().as_secs_f64() * 1000.0;
            return;
        }

        let mut dirty_tiles = Vec::with_capacity(COALESCE_TILE_THRESHOLD + 1);
        if tx0 == tx1 && ty0 == ty1 {
            let rx0 = tx0 * self.tile_w;
            let ry0 = ty0 * self.tile_h;
            dirty_tiles.push((
                tx0,
                ty0,
                rx0,
                ry0,
                self.tile_w.min(w - rx0),
                self.tile_h.min(h - ry0),
            ));
        } else {
            for ty in ty0..=ty1 {
                let ry0 = ty * self.tile_h;
                let th = self.tile_h.min(h - ry0);
                for tx in tx0..=tx1 {
                    let rx0 = tx * self.tile_w;
                    let tw = self.tile_w.min(w - rx0);
                    if simd::find_dirty_box(
                        bgra,
                        stride,
                        &self.prev_bgra,
                        w * 4,
                        rx0,
                        ry0,
                        rx0 + tw,
                        ry0 + th,
                    )
                    .is_some()
                    {
                        dirty_tiles.push((tx, ty, rx0, ry0, tw, th));
                        if dirty_tiles.len() > COALESCE_TILE_THRESHOLD {
                            self.send_coalesced_or_full(tty, bgra, stride, w, h, x0, y0, x1, y1);
                            self.stats.total_render_ms += started.elapsed().as_secs_f64() * 1000.0;
                            return;
                        }
                    }
                }
            }
        }

        if dirty_tiles.is_empty() {
            self.stats.total_render_ms += started.elapsed().as_secs_f64() * 1000.0;
            return;
        }

        self.out_scratch.clear();
        self.out_scratch.extend_from_slice(SYNC_BEGIN);

        for (tx, ty, rx0, ry0, tw, th) in dirty_tiles {
            let id = FIRST_TILE_ID + (ty * cols + tx) as u32;
            let row = ry0 / self.cell_h + 1;
            let col = rx0 / self.cell_w + 1;

            let tile_fit = if self.use_cell_fit {
                if tw % self.cell_w == 0 && th % self.cell_h == 0 {
                    Some(((tw / self.cell_w) as u16, (th / self.cell_h) as u16))
                } else {
                    self.send_full_frame(tty, bgra, stride, w, h);
                    self.retain_full_frame(bgra, stride, w, h);
                    self.stats.total_render_ms += started.elapsed().as_secs_f64() * 1000.0;
                    return;
                }
            } else {
                None
            };

            if self.append_rect(id, 2, bgra, stride, rx0, ry0, tw, th, row, col, tile_fit) {
                self.active_overlay_ids.insert(id);
                copy_subrect(&mut self.prev_bgra, w * 4, bgra, stride, rx0, ry0, tw, th);
            }
        }

        self.out_scratch.extend_from_slice(SYNC_END);
        let sent = self.out_scratch.len() as u64;
        tty.write_bytes(&self.out_scratch);

        self.stats.bytes_sent += sent;
        self.stats.frames_drawn += 1;
        self.stats.tile_frames += 1;
        self.stats.total_render_ms += started.elapsed().as_secs_f64() * 1000.0;
    }

    /// Uploads a single cell-aligned dirty strip (great for scrolling under a static browser
    /// toolbar!) when it saves >=25% pixels, otherwise uploads a clean full frame with zero-copy swap.
    fn send_coalesced_or_full(
        &mut self,
        tty: &Tty,
        bgra: &mut Vec<u8>,
        stride: usize,
        w: usize,
        h: usize,
        x0: usize,
        y0: usize,
        x1: usize,
        y1: usize,
    ) {
        // Snap dirty bounding box outward to exact cell boundaries
        let sx0 = (x0 / self.cell_w) * self.cell_w;
        let sy0 = (y0 / self.cell_h) * self.cell_h;
        let sx1 = (((x1 + self.cell_w - 1) / self.cell_w) * self.cell_w).min(w);
        let sy1 = (((y1 + self.cell_h - 1) / self.cell_h) * self.cell_h).min(h);
        let sw = sx1.saturating_sub(sx0);
        let sh = sy1.saturating_sub(sy0);

        let aligned_ok =
            !self.use_cell_fit || (sw % self.cell_w == 0 && sh % self.cell_h == 0);
        let saves_bandwidth = sw > 0 && sh > 0 && (sw * sh * 4 < w * h * 3);

        if aligned_ok && saves_bandwidth {
            let row = sy0 / self.cell_h + 1;
            let col = sx0 / self.cell_w + 1;
            let fit = if self.use_cell_fit {
                Some(((sw / self.cell_w) as u16, (sh / self.cell_h) as u16))
            } else {
                None
            };

            self.out_scratch.clear();
            self.out_scratch.extend_from_slice(SYNC_BEGIN);

            // Clear any small tile overlays that could sit above the strip
            if !self.active_overlay_ids.is_empty() {
                for &id in &self.active_overlay_ids {
                    if id != STRIP_OVERLAY_ID {
                        let _ = write!(self.out_scratch, "\x1b_Ga=d,d=I,i={id},q=2\x1b\\");
                    }
                }
                self.active_overlay_ids.retain(|&id| id == STRIP_OVERLAY_ID);
            }

            if self.append_rect(STRIP_OVERLAY_ID, 1, bgra, stride, sx0, sy0, sw, sh, row, col, fit) {
                self.active_overlay_ids.insert(STRIP_OVERLAY_ID);
                copy_subrect(&mut self.prev_bgra, w * 4, bgra, stride, sx0, sy0, sw, sh);
            }

            self.out_scratch.extend_from_slice(SYNC_END);
            let sent = self.out_scratch.len() as u64;
            tty.write_bytes(&self.out_scratch);

            self.stats.bytes_sent += sent;
            self.stats.frames_drawn += 1;
            self.stats.strip_frames += 1;
            return;
        }

        self.send_full_frame(tty, bgra, stride, w, h);
        self.retain_full_frame(bgra, stride, w, h);
    }

    fn retain_full_frame(&mut self, bgra: &mut Vec<u8>, stride: usize, w: usize, h: usize) {
        let tight_len = w * h * 4;
        if stride == w * 4 && bgra.len() == tight_len {
            // Zero-copy O(1) pointer swap!
            std::mem::swap(&mut self.prev_bgra, bgra);
        } else {
            copy_subrect(&mut self.prev_bgra, w * 4, bgra, stride, 0, 0, w, h);
        }
    }

    fn send_full_frame(&mut self, tty: &Tty, bgra: &[u8], stride: usize, w: usize, h: usize) {
        self.out_scratch.clear();
        self.out_scratch.extend_from_slice(SYNC_BEGIN);

        if self.stats.frames_drawn == 0 {
            self.out_scratch.extend_from_slice(b"\x1b[2J");
        }

        if !self.active_overlay_ids.is_empty() {
            for &id in &self.active_overlay_ids {
                let _ = write!(self.out_scratch, "\x1b_Ga=d,d=I,i={id},q=2\x1b\\");
            }
            self.active_overlay_ids.clear();
        }

        let cell_fit = if self.use_cell_fit {
            Some((self.pane_cols, self.pane_rows))
        } else {
            None
        };
        self.append_rect(1, 0, bgra, stride, 0, 0, w, h, 1, 1, cell_fit);

        self.out_scratch.extend_from_slice(SYNC_END);
        let sent = self.out_scratch.len() as u64;
        tty.write_bytes(&self.out_scratch);

        self.stats.bytes_sent += sent;
        self.stats.frames_drawn += 1;
        self.stats.full_frames += 1;
    }

    #[allow(clippy::too_many_arguments)]
    fn append_rect(
        &mut self,
        id: u32,
        z_index: i32,
        bgra: &[u8],
        stride: usize,
        x0: usize,
        y0: usize,
        w: usize,
        h: usize,
        row: usize,
        col: usize,
        cell_fit: Option<(u16, u16)>,
    ) -> bool {
        let fit_str = match cell_fit {
            Some((fc, fr)) => format!(",c={fc},r={fr}"),
            None => String::new(),
        };

        match self.transport {
            KittyTransport::Shm => {
                self.shm_counter = self.shm_counter.wrapping_add(1);
                let name = format!("{}{}", self.pid_prefix, self.shm_counter);
                let size = w * h * 4;
                if !write_posix_shm_swizzled(&name, bgra, stride, x0, y0, w, h) {
                    return false;
                }
                self.b64_scratch.clear();
                base64::engine::general_purpose::STANDARD
                    .encode_string(name.as_bytes(), &mut self.b64_scratch);
                let _ = write!(
                    self.out_scratch,
                    "\x1b[{row};{col}H\x1b_Ga=T,f=32,s={w},v={h},i={id},p=1,z={z_index},q=2,C=1,t=s,S={size}{fit_str};{}\x1b\\",
                    self.b64_scratch
                );
                self.stats.uploads += 1;
                true
            }
            KittyTransport::DirectZlib => {
                // RGB24 (`f=24`) drops unused alpha channel = 25% less data for zlib + base64!
                simd::swizzle_bgra_to_rgb24(bgra, stride, x0, y0, w, h, &mut self.rgb_scratch);

                self.compress_scratch.clear();
                let mut enc = ZlibEncoder::new(
                    std::mem::take(&mut self.compress_scratch),
                    Compression::fast(),
                );
                if enc.write_all(&self.rgb_scratch).is_err() {
                    return false;
                }
                self.compress_scratch = match enc.finish() {
                    Ok(v) => v,
                    Err(_) => return false,
                };

                self.b64_scratch.clear();
                base64::engine::general_purpose::STANDARD
                    .encode_string(&self.compress_scratch, &mut self.b64_scratch);

                emit_chunked_direct(
                    &mut self.out_scratch,
                    &self.b64_scratch,
                    &format!(
                        "\x1b[{row};{col}H\x1b_Ga=T,f=24,s={w},v={h},i={id},p=1,z={z_index},q=2,C=1,t=d,o=z{fit_str}"
                    ),
                );
                self.stats.uploads += 1;
                true
            }
            KittyTransport::DirectRaw => {
                simd::swizzle_bgra_to_rgb24(bgra, stride, x0, y0, w, h, &mut self.rgb_scratch);
                self.b64_scratch.clear();
                base64::engine::general_purpose::STANDARD
                    .encode_string(&self.rgb_scratch, &mut self.b64_scratch);

                emit_chunked_direct(
                    &mut self.out_scratch,
                    &self.b64_scratch,
                    &format!(
                        "\x1b[{row};{col}H\x1b_Ga=T,f=24,s={w},v={h},i={id},p=1,z={z_index},q=2,C=1,t=d{fit_str}"
                    ),
                );
                self.stats.uploads += 1;
                true
            }
        }
    }
}

fn emit_chunked_direct(out: &mut Vec<u8>, b64: &str, first_header: &str) {
    let bytes = b64.as_bytes();
    if bytes.len() <= CHUNK_SIZE {
        out.extend_from_slice(first_header.as_bytes());
        out.extend_from_slice(b",m=0;");
        out.extend_from_slice(bytes);
        out.extend_from_slice(b"\x1b\\");
        return;
    }

    let mut offset = 0;
    let mut first = true;
    while offset < bytes.len() {
        let end = (offset + CHUNK_SIZE).min(bytes.len());
        let more = if end < bytes.len() { 1 } else { 0 };
        if first {
            out.extend_from_slice(first_header.as_bytes());
            let _ = write!(out, ",m={more};");
            first = false;
        } else {
            let _ = write!(out, "\x1b_Gm={more};");
        }
        out.extend_from_slice(&bytes[offset..end]);
        out.extend_from_slice(b"\x1b\\");
        offset = end;
    }
}

/// Fused zero-copy POSIX SHM create + SIMD BGRA->RGBA swizzle directly into mmap'd memory!
fn write_posix_shm_swizzled(
    name: &str,
    bgra: &[u8],
    src_stride: usize,
    x0: usize,
    y0: usize,
    w: usize,
    h: usize,
) -> bool {
    let size = w * h * 4;
    let c_name = match std::ffi::CString::new(name) {
        Ok(c) => c,
        Err(_) => return false,
    };
    unsafe {
        let fd = libc::shm_open(c_name.as_ptr(), libc::O_CREAT | libc::O_RDWR, 0o600);
        if fd < 0 {
            return false;
        }
        if libc::ftruncate(fd, size as libc::off_t) != 0 {
            libc::close(fd);
            libc::shm_unlink(c_name.as_ptr());
            return false;
        }
        let ptr = libc::mmap(
            std::ptr::null_mut(),
            size,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_SHARED,
            fd,
            0,
        );
        libc::close(fd);
        if ptr == libc::MAP_FAILED {
            libc::shm_unlink(c_name.as_ptr());
            return false;
        }
        let src_ptr = bgra.as_ptr().add(y0 * src_stride + x0 * 4);
        simd::swizzle_bgra_to_rgba_opaque_ptr(src_ptr, src_stride, ptr as *mut u8, w * 4, w, h);
        libc::munmap(ptr, size);
        true
    }
}

fn copy_subrect(
    dst: &mut [u8],
    dst_stride: usize,
    src: &[u8],
    src_stride: usize,
    x0: usize,
    y0: usize,
    w: usize,
    h: usize,
) {
    let row_bytes = w * 4;
    if x0 == 0 && y0 == 0 && dst_stride == row_bytes && src_stride == row_bytes {
        dst[..h * row_bytes].copy_from_slice(&src[..h * row_bytes]);
    } else {
        for y in y0..y0 + h {
            let s = y * src_stride + x0 * 4;
            let d = y * dst_stride + x0 * 4;
            dst[d..d + row_bytes].copy_from_slice(&src[s..s + row_bytes]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dirty_box_detects_single_pixel() {
        let a = vec![0u8; 16 * 16 * 4];
        let mut b = a.clone();
        let off = (5 * 16 + 7) * 4;
        b[off] = 255;
        assert_eq!(simd::find_dirty_box(&b, 64, &a, 64, 0, 0, 16, 16), Some((7, 5, 8, 6)));
        assert_eq!(simd::find_dirty_box(&a, 64, &a, 64, 0, 0, 16, 16), None);
    }
}
