//! Built-in performance benchmark (`terminal-app bench`) measuring:
//! 1. Hardware SIMD dirty-box diff speed (unchanged & scrolling frames)
//! 2. Hardware SIMD BGRA->RGBA swizzle speed
//! 3. Live Xvfb MIT-SHM capture + SIMD diff + swizzle sustained FPS (on Linux)

use std::time::Instant;

use crate::simd;

pub fn run() -> i32 {
    println!(
        "terminal-app {} benchmark ({}-{})",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH
    );

    #[cfg(target_arch = "x86_64")]
    println!(
        "  SIMD: {}",
        if std::arch::is_x86_feature_detected!("avx2") {
            "x86_64 AVX2 (64B diff, 32B swizzle)"
        } else {
            "x86_64 scalar"
        }
    );
    #[cfg(target_arch = "aarch64")]
    println!("  SIMD: aarch64 NEON (64B diff, 16B vqtbl1q swizzle)");

    for &(label, w, h) in &[
        ("iPhone 3x mobile render (735x1350)", 735usize, 1350usize),
        ("MacBook split (1280x1440)", 1280, 1440),
        ("MacBook 2K Retina (2560x1600)", 2560, 1600),
    ] {
        let len = w * h * 4;
        let mut cur = vec![0x33u8; len];
        let prev = cur.clone();
        let mut dst = vec![0u8; len];

        // 1. Unchanged diff (idle)
        let iters = 60;
        let t0 = Instant::now();
        for _ in 0..iters {
            std::hint::black_box(simd::find_dirty_box(&cur, w * 4, &prev, w * 4, 0, 0, w, h));
        }
        let idle_ms = t0.elapsed().as_secs_f64() * 1000.0 / iters as f64;

        // 2. Scroll frame (80% below static top toolbar changed)
        let y_start = h / 5;
        for b in &mut cur[y_start * w * 4..] {
            *b = 0x77;
        }
        let t1 = Instant::now();
        for _ in 0..iters {
            let box_res = simd::find_dirty_box(&cur, w * 4, &prev, w * 4, 0, 0, w, h).unwrap();
            let (x0, y0, x1, y1) = box_res;
            unsafe {
                simd::swizzle_bgra_to_rgba_opaque_ptr(
                    cur.as_ptr().add(y0 * w * 4 + x0 * 4),
                    w * 4,
                    dst.as_mut_ptr(),
                    (x1 - x0) * 4,
                    x1 - x0,
                    y1 - y0,
                );
            }
            std::hint::black_box(&dst[..16]);
        }
        let scroll_ms = t1.elapsed().as_secs_f64() * 1000.0 / iters as f64;
        let max_fps = 1000.0 / scroll_ms;

        println!(
            "  {:<36} idle_diff={:.2}ms  scroll_diff+swizzle={:.2}ms  (headroom: {:.0} fps)",
            label, idle_ms, scroll_ms, max_fps
        );
    }

    #[cfg(target_os = "linux")]
    bench_linux_xvfb_capture();

    0
}

#[cfg(target_os = "linux")]
fn bench_linux_xvfb_capture() {
    use crate::backend::linux::LinuxBackend;
    use crate::backend::{DisplayBackend, LaunchConfig};

    let app = if crate::backend::linux::find_in_path("xclock").is_some() {
        "xclock"
    } else if crate::browser::find_chrome().is_some() {
        "chrome"
    } else {
        return;
    };

    for &(label, w, h) in &[
        ("Xvfb MIT-SHM capture (735x1350)", 735u32, 1350u32),
        ("Xvfb MIT-SHM capture (2560x1600)", 2560u32, 1600u32),
    ] {
        let cfg = LaunchConfig {
            app: app.into(),
            app_args: vec![],
            width: w,
            height: h,
            dpr: 2.0,
            fps: 120,
            app_mode: false,
            mobile_ua: false,
            window_title: None,
            keep_running: false,
            no_virtual_display: false,
            display_override: None,
            profile_dir: None,
        };
        let Ok(mut b) = LinuxBackend::launch(cfg) else {
            return;
        };
        let mut buf = Vec::new();
        let mut dst = vec![0u8; (w * h * 4) as usize];
        // Warmup
        let _ = b.capture_bgra(&mut buf);
        let frames = 120;
        let t0 = Instant::now();
        for _ in 0..frames {
            let _ = b.capture_bgra(&mut buf);
            unsafe {
                simd::swizzle_bgra_to_rgba_opaque_ptr(
                    buf.as_ptr(),
                    (w * 4) as usize,
                    dst.as_mut_ptr(),
                    (w * 4) as usize,
                    w as usize,
                    h as usize,
                );
            }
        }
        let elapsed = t0.elapsed().as_secs_f64();
        let ms = elapsed * 1000.0 / frames as f64;
        let fps = frames as f64 / elapsed;
        println!(
            "  {:<36} capture+swizzle={:.2}ms/frame ({:.0} fps sustained)",
            label, ms, fps
        );
        b.shutdown();
    }
}
