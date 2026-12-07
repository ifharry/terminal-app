//! SIMD-accelerated pixel diffing and BGRA/BGRX swizzling:
//! - x86_64: runtime-dispatched AVX2 (64 bytes/iter diff, 32 bytes/iter shuffle swizzle)
//! - aarch64: ARM64 NEON (64 bytes/iter diff, 16 bytes/iter `vqtbl1q_u8` swizzle)
//! - Fallback: fast 64-bit word scan and chunked scalar swizzle

/// Finds tight dirty bounding box `(min_x, min_y, max_x_excl, max_y_excl)` in pixels
/// inside `[rx0..rx1, ry0..ry1]` comparing two 32bpp buffers (`cur` and `prev`).
pub fn find_dirty_box(
    cur: &[u8],
    cur_stride: usize,
    prev: &[u8],
    prev_stride: usize,
    rx0: usize,
    ry0: usize,
    rx1: usize,
    ry1: usize,
) -> Option<(usize, usize, usize, usize)> {
    if rx0 >= rx1 || ry0 >= ry1 {
        return None;
    }

    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            return unsafe {
                find_dirty_box_avx2(cur, cur_stride, prev, prev_stride, rx0, ry0, rx1, ry1)
            };
        }
    }

    #[cfg(target_arch = "aarch64")]
    {
        return unsafe {
            find_dirty_box_neon(cur, cur_stride, prev, prev_stride, rx0, ry0, rx1, ry1)
        };
    }

    #[allow(unreachable_code)]
    find_dirty_box_scalar(cur, cur_stride, prev, prev_stride, rx0, ry0, rx1, ry1)
}

/// Converts a 32bpp BGRA/BGRX rectangle `(w x h)` directly into opaque RGBA8888 (`A = 0xff`).
///
/// # Safety
/// `dst` must be writable for at least `h * dst_stride` bytes (or `(h-1)*dst_stride + w*4`).
pub unsafe fn swizzle_bgra_to_rgba_opaque_ptr(
    src: *const u8,
    src_stride: usize,
    dst: *mut u8,
    dst_stride: usize,
    w: usize,
    h: usize,
) {
    if w == 0 || h == 0 {
        return;
    }

    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            swizzle_bgra_rgba_avx2(src, src_stride, dst, dst_stride, w, h);
            return;
        }
    }

    #[cfg(target_arch = "aarch64")]
    {
        swizzle_bgra_rgba_neon(src, src_stride, dst, dst_stride, w, h);
        return;
    }

    #[allow(unreachable_code)]
    swizzle_bgra_rgba_scalar(src, src_stride, dst, dst_stride, w, h);
}

/// Converts a 32bpp BGRA/BGRX rectangle into tightly packed 24bpp RGB (`w * h * 3` bytes)
/// for low-bandwidth direct compressed Kitty graphics (`f=24,o=z`).
pub fn swizzle_bgra_to_rgb24(
    src: &[u8],
    src_stride: usize,
    x0: usize,
    y0: usize,
    w: usize,
    h: usize,
    dst: &mut Vec<u8>,
) {
    dst.clear();
    dst.resize(w * h * 3, 0);
    let mut out_off = 0;
    for y in y0..y0 + h {
        let row = &src[y * src_stride + x0 * 4..y * src_stride + (x0 + w) * 4];
        for px in row.chunks_exact(4) {
            dst[out_off] = px[2];
            dst[out_off + 1] = px[1];
            dst[out_off + 2] = px[0];
            out_off += 3;
        }
    }
}

fn find_dirty_box_scalar(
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
    let len_px = rx1 - rx0;

    for y in ry0..ry1 {
        let c_row = &cur[y * cur_stride + rx0 * 4..y * cur_stride + rx1 * 4];
        let p_row = &prev[y * prev_stride + rx0 * 4..y * prev_stride + rx1 * 4];
        if c_row == p_row {
            continue;
        }

        let mut first_px = len_px;
        let mut x = 0;
        while x + 2 <= len_px {
            let o = x * 4;
            let a = u64::from_ne_bytes(c_row[o..o + 8].try_into().unwrap());
            let b = u64::from_ne_bytes(p_row[o..o + 8].try_into().unwrap());
            if a != b {
                first_px = if c_row[o..o + 4] != p_row[o..o + 4] { x } else { x + 1 };
                break;
            }
            x += 2;
        }
        if first_px == len_px && x < len_px && c_row[x * 4..x * 4 + 4] != p_row[x * 4..x * 4 + 4] {
            first_px = x;
        }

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

unsafe fn swizzle_bgra_rgba_scalar(
    src: *const u8,
    src_stride: usize,
    dst: *mut u8,
    dst_stride: usize,
    w: usize,
    h: usize,
) {
    for y in 0..h {
        let sr = src.add(y * src_stride);
        let dr = dst.add(y * dst_stride);
        for x in 0..w {
            let o = x * 4;
            *dr.add(o) = *sr.add(o + 2);
            *dr.add(o + 1) = *sr.add(o + 1);
            *dr.add(o + 2) = *sr.add(o);
            *dr.add(o + 3) = 0xff;
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn find_dirty_box_avx2(
    cur: &[u8],
    cur_stride: usize,
    prev: &[u8],
    prev_stride: usize,
    rx0: usize,
    ry0: usize,
    rx1: usize,
    ry1: usize,
) -> Option<(usize, usize, usize, usize)> {
    use std::arch::x86_64::*;

    let mut min_x = rx1;
    let mut max_x = rx0;
    let mut min_y = ry1;
    let mut max_y = ry0;
    let mut dirty = false;
    let len_bytes = (rx1 - rx0) * 4;

    for y in ry0..ry1 {
        let c_ptr = cur.as_ptr().add(y * cur_stride + rx0 * 4);
        let p_ptr = prev.as_ptr().add(y * prev_stride + rx0 * 4);

        // Fast forward scan: 64 bytes (16 pixels) per iteration
        let mut first_byte = len_bytes;
        let mut off = 0usize;
        while off + 64 <= len_bytes {
            let c0 = _mm256_loadu_si256(c_ptr.add(off) as *const __m256i);
            let p0 = _mm256_loadu_si256(p_ptr.add(off) as *const __m256i);
            let c1 = _mm256_loadu_si256(c_ptr.add(off + 32) as *const __m256i);
            let p1 = _mm256_loadu_si256(p_ptr.add(off + 32) as *const __m256i);
            let eq0 = _mm256_cmpeq_epi8(c0, p0);
            let eq1 = _mm256_cmpeq_epi8(c1, p1);
            let both = _mm256_and_si256(eq0, eq1);
            if _mm256_movemask_epi8(both) != -1 {
                let m0 = (!_mm256_movemask_epi8(eq0)) as u32;
                if m0 != 0 {
                    first_byte = off + m0.trailing_zeros() as usize;
                } else {
                    let m1 = (!_mm256_movemask_epi8(eq1)) as u32;
                    first_byte = off + 32 + m1.trailing_zeros() as usize;
                }
                break;
            }
            off += 64;
        }
        if first_byte == len_bytes {
            while off + 32 <= len_bytes {
                let c0 = _mm256_loadu_si256(c_ptr.add(off) as *const __m256i);
                let p0 = _mm256_loadu_si256(p_ptr.add(off) as *const __m256i);
                let m0 = (!_mm256_movemask_epi8(_mm256_cmpeq_epi8(c0, p0))) as u32;
                if m0 != 0 {
                    first_byte = off + m0.trailing_zeros() as usize;
                    break;
                }
                off += 32;
            }
        }
        if first_byte == len_bytes {
            while off < len_bytes {
                if *c_ptr.add(off) != *p_ptr.add(off) {
                    first_byte = off;
                    break;
                }
                off += 1;
            }
        }
        if first_byte == len_bytes {
            continue;
        }

        // Fast backward scan from row end down to first_byte
        let mut last_byte = first_byte;
        let mut roff = len_bytes;
        while roff >= first_byte + 32 {
            roff -= 32;
            let c0 = _mm256_loadu_si256(c_ptr.add(roff) as *const __m256i);
            let p0 = _mm256_loadu_si256(p_ptr.add(roff) as *const __m256i);
            let m0 = (!_mm256_movemask_epi8(_mm256_cmpeq_epi8(c0, p0))) as u32;
            if m0 != 0 {
                last_byte = roff + 31 - m0.leading_zeros() as usize;
                break;
            }
        }
        if last_byte == first_byte && roff > first_byte {
            let mut b = roff;
            while b > first_byte {
                b -= 1;
                if *c_ptr.add(b) != *p_ptr.add(b) {
                    last_byte = b;
                    break;
                }
            }
        }

        dirty = true;
        if y < min_y {
            min_y = y;
        }
        if y + 1 > max_y {
            max_y = y + 1;
        }
        let abs_first = rx0 + (first_byte / 4);
        let abs_last = rx0 + (last_byte / 4) + 1;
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

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn swizzle_bgra_rgba_avx2(
    src: *const u8,
    src_stride: usize,
    dst: *mut u8,
    dst_stride: usize,
    w: usize,
    h: usize,
) {
    use std::arch::x86_64::*;

    let shuf = _mm256_setr_epi8(
        2, 1, 0, 3, 6, 5, 4, 7, 10, 9, 8, 11, 14, 13, 12, 15,
        2, 1, 0, 3, 6, 5, 4, 7, 10, 9, 8, 11, 14, 13, 12, 15,
    );
    let alpha_ff = _mm256_set1_epi32(0xff00_0000u32 as i32);

    for y in 0..h {
        let sr = src.add(y * src_stride);
        let dr = dst.add(y * dst_stride);
        let mut x = 0usize;
        while x + 16 <= w {
            let o0 = x * 4;
            let o1 = o0 + 32;
            let v0 = _mm256_loadu_si256(sr.add(o0) as *const __m256i);
            let v1 = _mm256_loadu_si256(sr.add(o1) as *const __m256i);
            let s0 = _mm256_or_si256(_mm256_shuffle_epi8(v0, shuf), alpha_ff);
            let s1 = _mm256_or_si256(_mm256_shuffle_epi8(v1, shuf), alpha_ff);
            _mm256_storeu_si256(dr.add(o0) as *mut __m256i, s0);
            _mm256_storeu_si256(dr.add(o1) as *mut __m256i, s1);
            x += 16;
        }
        while x + 8 <= w {
            let o0 = x * 4;
            let v0 = _mm256_loadu_si256(sr.add(o0) as *const __m256i);
            let s0 = _mm256_or_si256(_mm256_shuffle_epi8(v0, shuf), alpha_ff);
            _mm256_storeu_si256(dr.add(o0) as *mut __m256i, s0);
            x += 8;
        }
        while x < w {
            let o = x * 4;
            *dr.add(o) = *sr.add(o + 2);
            *dr.add(o + 1) = *sr.add(o + 1);
            *dr.add(o + 2) = *sr.add(o);
            *dr.add(o + 3) = 0xff;
            x += 1;
        }
    }
}

#[cfg(target_arch = "aarch64")]
unsafe fn find_dirty_box_neon(
    cur: &[u8],
    cur_stride: usize,
    prev: &[u8],
    prev_stride: usize,
    rx0: usize,
    ry0: usize,
    rx1: usize,
    ry1: usize,
) -> Option<(usize, usize, usize, usize)> {
    use std::arch::aarch64::*;

    let mut min_x = rx1;
    let mut max_x = rx0;
    let mut min_y = ry1;
    let mut max_y = ry0;
    let mut dirty = false;
    let len_bytes = (rx1 - rx0) * 4;

    for y in ry0..ry1 {
        let c_ptr = cur.as_ptr().add(y * cur_stride + rx0 * 4);
        let p_ptr = prev.as_ptr().add(y * prev_stride + rx0 * 4);

        let mut first_byte = len_bytes;
        let mut off = 0usize;
        while off + 64 <= len_bytes {
            let e0 = vceqq_u8(vld1q_u8(c_ptr.add(off)), vld1q_u8(p_ptr.add(off)));
            let e1 = vceqq_u8(vld1q_u8(c_ptr.add(off + 16)), vld1q_u8(p_ptr.add(off + 16)));
            let e2 = vceqq_u8(vld1q_u8(c_ptr.add(off + 32)), vld1q_u8(p_ptr.add(off + 32)));
            let e3 = vceqq_u8(vld1q_u8(c_ptr.add(off + 48)), vld1q_u8(p_ptr.add(off + 48)));
            let all = vminq_u8(vminq_u8(e0, e1), vminq_u8(e2, e3));
            if vminvq_u8(all) != 0xff {
                for b in off..off + 64 {
                    if *c_ptr.add(b) != *p_ptr.add(b) {
                        first_byte = b;
                        break;
                    }
                }
                break;
            }
            off += 64;
        }
        if first_byte == len_bytes {
            while off < len_bytes {
                if *c_ptr.add(off) != *p_ptr.add(off) {
                    first_byte = off;
                    break;
                }
                off += 1;
            }
        }
        if first_byte == len_bytes {
            continue;
        }

        let mut last_byte = first_byte;
        let mut roff = len_bytes;
        while roff >= first_byte + 16 {
            roff -= 16;
            let eq = vceqq_u8(vld1q_u8(c_ptr.add(roff)), vld1q_u8(p_ptr.add(roff)));
            if vminvq_u8(eq) != 0xff {
                for b in (roff..roff + 16).rev() {
                    if *c_ptr.add(b) != *p_ptr.add(b) {
                        last_byte = b;
                        break;
                    }
                }
                break;
            }
        }
        if last_byte == first_byte && roff > first_byte {
            for b in (first_byte..roff).rev() {
                if *c_ptr.add(b) != *p_ptr.add(b) {
                    last_byte = b;
                    break;
                }
            }
        }

        dirty = true;
        if y < min_y {
            min_y = y;
        }
        if y + 1 > max_y {
            max_y = y + 1;
        }
        let abs_first = rx0 + (first_byte / 4);
        let abs_last = rx0 + (last_byte / 4) + 1;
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

#[cfg(target_arch = "aarch64")]
unsafe fn swizzle_bgra_rgba_neon(
    src: *const u8,
    src_stride: usize,
    dst: *mut u8,
    dst_stride: usize,
    w: usize,
    h: usize,
) {
    use std::arch::aarch64::*;

    let idx_arr: [u8; 16] = [2, 1, 0, 3, 6, 5, 4, 7, 10, 9, 8, 11, 14, 13, 12, 15];
    let idx = vld1q_u8(idx_arr.as_ptr());
    let alpha_arr: [u8; 16] = [0, 0, 0, 0xff, 0, 0, 0, 0xff, 0, 0, 0, 0xff, 0, 0, 0, 0xff];
    let alpha = vld1q_u8(alpha_arr.as_ptr());

    for y in 0..h {
        let sr = src.add(y * src_stride);
        let dr = dst.add(y * dst_stride);
        let mut x = 0usize;
        while x + 4 <= w {
            let o = x * 4;
            let v = vld1q_u8(sr.add(o));
            let s = vorrq_u8(vqtbl1q_u8(v, idx), alpha);
            vst1q_u8(dr.add(o), s);
            x += 4;
        }
        while x < w {
            let o = x * 4;
            *dr.add(o) = *sr.add(o + 2);
            *dr.add(o + 1) = *sr.add(o + 1);
            *dr.add(o + 2) = *sr.add(o);
            *dr.add(o + 3) = 0xff;
            x += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simd_dirty_box_matches_scalar_for_various_widths() {
        for &(w, h) in &[(13, 9), (64, 16), (137, 29), (320, 48)] {
            let mut a = vec![0x44u8; w * h * 4];
            let b = a.clone();
            assert_eq!(find_dirty_box(&a, w * 4, &b, w * 4, 0, 0, w, h), None);

            // Mutate two pixels at odd coordinates
            let p1 = (2 * w + 3) * 4;
            let p2 = ((h - 2) * w + (w - 3)) * 4;
            a[p1 + 1] ^= 0x01;
            a[p2 + 2] ^= 0x80;

            let expected = find_dirty_box_scalar(&a, w * 4, &b, w * 4, 0, 0, w, h);
            let actual = find_dirty_box(&a, w * 4, &b, w * 4, 0, 0, w, h);
            assert_eq!(actual, expected);
            assert_eq!(actual, Some((3, 2, w - 2, h - 1)));
        }
    }

    #[test]
    fn simd_swizzle_matches_scalar_exact() {
        let w = 73usize;
        let h = 5usize;
        let src: Vec<u8> = (0..w * h * 4).map(|i| (i * 37 % 251) as u8).collect();
        let mut dst_simd = vec![0u8; w * h * 4];
        let mut dst_scalar = vec![0u8; w * h * 4];
        unsafe {
            swizzle_bgra_to_rgba_opaque_ptr(src.as_ptr(), w * 4, dst_simd.as_mut_ptr(), w * 4, w, h);
            swizzle_bgra_rgba_scalar(src.as_ptr(), w * 4, dst_scalar.as_mut_ptr(), w * 4, w, h);
        }
        assert_eq!(dst_simd, dst_scalar);
    }
}
