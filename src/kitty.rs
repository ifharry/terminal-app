//! High-performance Kitty Graphics Protocol renderer.
//!
//! Supports:
//! - `KittyTransport::Shm` (`t=s`): zero-copy POSIX shared memory for local terminals
//! - `KittyTransport::DirectZlib` (`t=d,f=32,o=z`): fast zlib-compressed inline base64 chunks
//!   that work seamlessly over remote Rex (MacBook/iPhone connected to Linux!) and SSH
//! - `KittyTransport::DirectRaw` (`t=d,f=32`): uncompressed inline base64 fallback
//!
//! Optimizations:
//! - Fast 64-bit word scan for tight dirty bounding box diffing
//! - Cell-aligned dirty tile uploads (1..4 tiles) with automatic coalescing into a full frame
//! - Synchronized output (`\x1b[?2026h` ... `\x1b[?2026l`) for tear-free updates

use std::collections::HashSet;
use std::io::Write;
use std::time::Instant;

use base64::Engine as _;
use flate2::write::ZlibEncoder;
use flate2::Compression;

use crate::tty::{KittyTransport, Tty};

const SYNC_BEGIN: &[u8] = b"\x1b[?2026h";
const SYNC_END: &[u8] = b"\x1b[?2026l";
const COALESCE_TILE_THRESHOLD: usize = 4;
const CHUNK_SIZE: usize = 4096;

#[derive(Debug, Default, Clone)]
pub struct RenderStats {
    pub frames_seen: u64,
    pub frames_drawn: u64,
    pub full_frames: u64,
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
    prev_rgba: Vec<u8>,
    needs_full: bool,
    active_overlay_ids: HashSet<u32>,
    shm_counter: u64,
    pid_prefix: String,
    tile_scratch: Vec<u8>,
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
            prev_rgba: Vec::new(),
            needs_full: true,
            active_overlay_ids: HashSet::new(),
            shm_counter: 0,
            pid_prefix: format!("/tapp{}_", std::process::id()),
            tile_scratch: Vec::new(),
            compress_scratch: Vec::new(),
            b64_scratch: String::new(),
            out_scratch: Vec::with_capacity(65536),
            stats: RenderStats::default(),
        }
    }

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
        self.prev_rgba.clear();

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

    /// Renders an RGBA8888 frame (stride = `width * 4`).
    pub fn render_rgba(&mut self, tty: &Tty, rgba: &[u8], width: usize, height: usize) {
        let started = Instant::now();
        self.stats.frames_seen += 1;

        let w = width.min(self.pane_w);
        let h = height.min(self.pane_h);
        if w == 0 || h == 0 || rgba.len() < height * width * 4 {
            return;
        }

        let stride = width * 4;
        if w != self.frame_w || h != self.frame_h || self.prev_rgba.len() != w * h * 4 {
            self.frame_w = w;
            self.frame_h = h;
            self.prev_rgba.resize(w * h * 4, 0);
            self.needs_full = true;
        }

        if self.needs_full {
            self.needs_full = false;
            self.send_full_frame(tty, rgba, stride, w, h);
            copy_rect_into(&mut self.prev_rgba, rgba, stride, w, h);
            self.stats.total_render_ms += started.elapsed().as_secs_f64() * 1000.0;
            return;
        }

        // Fast dirty bounding box check
        let Some((x0, y0, x1, y1)) = find_dirty_box(rgba, stride, &self.prev_rgba, w * 4, 0, 0, w, h) else {
            self.stats.total_render_ms += started.elapsed().as_secs_f64() * 1000.0;
            return;
        };

        // Dirty-tile updates work in both 1:1 mode AND cell-aligned scaled mode (`c=tc, r=tr`)!
        let cols = (w + self.tile_w - 1) / self.tile_w;
        let rows = (h + self.tile_h - 1) / self.tile_h;
        let tx0 = x0 / self.tile_w;
        let tx1 = ((x1 - 1) / self.tile_w).min(cols - 1);
        let ty0 = y0 / self.tile_h;
        let ty1 = ((y1 - 1) / self.tile_h).min(rows - 1);

        let box_area = (x1 - x0) * (y1 - y0);
        let span_tiles = (tx1 - tx0 + 1) * (ty1 - ty0 + 1);

        if span_tiles > COALESCE_TILE_THRESHOLD * 2 || box_area * 3 > w * h {
            self.send_full_frame(tty, rgba, stride, w, h);
            copy_rect_into(&mut self.prev_rgba, rgba, stride, w, h);
            self.stats.total_render_ms += started.elapsed().as_secs_f64() * 1000.0;
            return;
        }

        let mut dirty_tiles = Vec::with_capacity(COALESCE_TILE_THRESHOLD + 1);
        if tx0 == tx1 && ty0 == ty1 {
            let rx0 = tx0 * self.tile_w;
            let ry0 = ty0 * self.tile_h;
            dirty_tiles.push((tx0, ty0, rx0, ry0, self.tile_w.min(w - rx0), self.tile_h.min(h - ry0)));
        } else {
            for ty in ty0..=ty1 {
                let ry0 = ty * self.tile_h;
                let th = self.tile_h.min(h - ry0);
                for tx in tx0..=tx1 {
                    let rx0 = tx * self.tile_w;
                    let tw = self.tile_w.min(w - rx0);
                    if find_dirty_box(rgba, stride, &self.prev_rgba, w * 4, rx0, ry0, rx0 + tw, ry0 + th).is_some() {
                        dirty_tiles.push((tx, ty, rx0, ry0, tw, th));
                        if dirty_tiles.len() > COALESCE_TILE_THRESHOLD {
                            self.send_full_frame(tty, rgba, stride, w, h);
                            copy_rect_into(&mut self.prev_rgba, rgba, stride, w, h);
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
            let id = (2 + ty * cols + tx) as u32;
            let row = ry0 / self.cell_h + 1;
            let col = rx0 / self.cell_w + 1;

            let tile_fit = if self.use_cell_fit {
                if tw % self.cell_w == 0 && th % self.cell_h == 0 {
                    Some(((tw / self.cell_w) as u16, (th / self.cell_h) as u16))
                } else {
                    self.send_full_frame(tty, rgba, stride, w, h);
                    copy_rect_into(&mut self.prev_rgba, rgba, stride, w, h);
                    self.stats.total_render_ms += started.elapsed().as_secs_f64() * 1000.0;
                    return;
                }
            } else {
                None
            };

            // Pack contiguous RGBA tile
            self.tile_scratch.clear();
            self.tile_scratch.reserve(tw * th * 4);
            for y in ry0..ry0 + th {
                let off = y * stride + rx0 * 4;
                self.tile_scratch.extend_from_slice(&rgba[off..off + tw * 4]);
                // Update prev_rgba in-place for this tile
                let poff = y * (w * 4) + rx0 * 4;
                self.prev_rgba[poff..poff + tw * 4].copy_from_slice(&rgba[off..off + tw * 4]);
            }

            if self.append_image(id, 1, tw, th, row, col, tile_fit) {
                self.active_overlay_ids.insert(id);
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

    fn send_full_frame(&mut self, tty: &Tty, rgba: &[u8], stride: usize, w: usize, h: usize) {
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

        // Pack contiguous RGBA frame into tile_scratch
        self.tile_scratch.clear();
        if stride == w * 4 {
            self.tile_scratch.extend_from_slice(&rgba[..w * h * 4]);
        } else {
            self.tile_scratch.reserve(w * h * 4);
            for y in 0..h {
                let off = y * stride;
                self.tile_scratch.extend_from_slice(&rgba[off..off + w * 4]);
            }
        }

        let cell_fit = if self.use_cell_fit {
            Some((self.pane_cols, self.pane_rows))
        } else {
            None
        };
        self.append_image(1, 0, w, h, 1, 1, cell_fit);

        self.out_scratch.extend_from_slice(SYNC_END);
        let sent = self.out_scratch.len() as u64;
        tty.write_bytes(&self.out_scratch);

        self.stats.bytes_sent += sent;
        self.stats.frames_drawn += 1;
        self.stats.full_frames += 1;
    }

    fn append_image(
        &mut self,
        id: u32,
        z_index: i32,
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
                let size = self.tile_scratch.len();
                if !write_posix_shm(&name, &self.tile_scratch) {
                    return false;
                }
                self.b64_scratch.clear();
                base64::engine::general_purpose::STANDARD.encode_string(name.as_bytes(), &mut self.b64_scratch);
                let _ = write!(
                    self.out_scratch,
                    "\x1b[{row};{col}H\x1b_Ga=T,f=32,s={w},v={h},i={id},p=1,z={z_index},q=2,C=1,t=s,S={size}{fit_str};{}\x1b\\",
                    self.b64_scratch
                );
                self.stats.uploads += 1;
                true
            }
            KittyTransport::DirectZlib => {
                self.compress_scratch.clear();
                let mut enc = ZlibEncoder::new(
                    std::mem::take(&mut self.compress_scratch),
                    Compression::fast(),
                );
                if enc.write_all(&self.tile_scratch).is_err() {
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
                        "\x1b[{row};{col}H\x1b_Ga=T,f=32,s={w},v={h},i={id},p=1,z={z_index},q=2,C=1,t=d,o=z{fit_str}"
                    ),
                );
                self.stats.uploads += 1;
                true
            }
            KittyTransport::DirectRaw => {
                self.b64_scratch.clear();
                base64::engine::general_purpose::STANDARD
                    .encode_string(&self.tile_scratch, &mut self.b64_scratch);

                emit_chunked_direct(
                    &mut self.out_scratch,
                    &self.b64_scratch,
                    &format!(
                        "\x1b[{row};{col}H\x1b_Ga=T,f=32,s={w},v={h},i={id},p=1,z={z_index},q=2,C=1,t=d{fit_str}"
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

fn write_posix_shm(name: &str, data: &[u8]) -> bool {
    let c_name = match std::ffi::CString::new(name) {
        Ok(c) => c,
        Err(_) => return false,
    };
    unsafe {
        let fd = libc::shm_open(c_name.as_ptr(), libc::O_CREAT | libc::O_RDWR, 0o600);
        if fd < 0 {
            return false;
        }
        if libc::ftruncate(fd, data.len() as libc::off_t) != 0 {
            libc::close(fd);
            libc::shm_unlink(c_name.as_ptr());
            return false;
        }
        let ptr = libc::mmap(
            std::ptr::null_mut(),
            data.len(),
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
        std::ptr::copy_nonoverlapping(data.as_ptr(), ptr as *mut u8, data.len());
        libc::munmap(ptr, data.len());
        true
    }
}

fn copy_rect_into(dst: &mut [u8], src: &[u8], src_stride: usize, w: usize, h: usize) {
    let row_bytes = w * 4;
    if src_stride == row_bytes {
        dst[..h * row_bytes].copy_from_slice(&src[..h * row_bytes]);
    } else {
        for y in 0..h {
            let s = y * src_stride;
            let d = y * row_bytes;
            dst[d..d + row_bytes].copy_from_slice(&src[s..s + row_bytes]);
        }
    }
}

/// Finds tight dirty bounding box `(min_x, min_y, max_x_excl, max_y_excl)` inside `[rx0..rx1, ry0..ry1]`.
fn find_dirty_box(
    cur: &[u8],
    cur_stride: usize,
    prev: &[u8],
    prev_stride: usize,
    rx0: usize,
    ry0: usize,
    rx1: usize,
    ry1: usize,
) -> Option<(usize, usize, usize, usize)> {
    let mut min_x = rx1;
    let mut max_x = rx0;
    let mut min_y = ry1;
    let mut max_y = ry0;
    let mut dirty = false;

    for y in ry0..ry1 {
        let c_row = &cur[y * cur_stride + rx0 * 4..y * cur_stride + rx1 * 4];
        let p_row = &prev[y * prev_stride + rx0 * 4..y * prev_stride + rx1 * 4];
        if c_row == p_row {
            continue;
        }

        // Find first differing pixel
        let mut first_px = rx1 - rx0;
        let len_px = rx1 - rx0;
        let mut x = 0;
        while x + 2 <= len_px {
            let o = x * 4;
            let a = u64::from_ne_bytes(c_row[o..o + 8].try_into().unwrap());
            let b = u64::from_ne_bytes(p_row[o..o + 8].try_into().unwrap());
            if a != b {
                let first_diff = if c_row[o..o + 4] != p_row[o..o + 4] { x } else { x + 1 };
                first_px = first_diff;
                break;
            }
            x += 2;
        }
        if first_px == len_px && x < len_px && c_row[x * 4..x * 4 + 4] != p_row[x * 4..x * 4 + 4] {
            first_px = x;
        }

        // Find last differing pixel
        let mut last_px = first_px;
        let mut rx = len_px;
        while rx >= 2 {
            rx -= 2;
            let o = rx * 4;
            let a = u64::from_ne_bytes(c_row[o..o + 8].try_into().unwrap());
            let b = u64::from_ne_bytes(p_row[o..o + 8].try_into().unwrap());
            if a != b {
                last_px = if c_row[o + 4..o + 8] != p_row[o + 4..o + 8] { rx + 1 } else { rx };
                break;
            }
            if rx <= first_px {
                break;
            }
        }
        if rx == 1 && c_row[0..4] != p_row[0..4] && last_px < 1 {
            last_px = 0;
        }

        dirty = true;
        if y < min_y {
            min_y = y;
        }
        if y + 1 > max_y {
            max_y = y + 1;
        }
        let abs_first = rx0 + first_px;
        let abs_last = rx0 + last_px + 1;
        if abs_first < min_x {
            min_x = abs_first;
        }
        if abs_last > max_x {
            max_x = abs_last;
        }
    }

    if dirty {
        Some((min_x, min_y, max_x, max_y))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dirty_box_detects_single_pixel() {
        let a = vec![0u8; 16 * 16 * 4];
        let mut b = a.clone();
        // Change pixel at (7, 5)
        let off = (5 * 16 + 7) * 4;
        b[off] = 255;
        assert_eq!(find_dirty_box(&b, 64, &a, 64, 0, 0, 16, 16), Some((7, 5, 8, 6)));
        assert_eq!(find_dirty_box(&a, 64, &a, 64, 0, 0, 16, 16), None);
    }
}
