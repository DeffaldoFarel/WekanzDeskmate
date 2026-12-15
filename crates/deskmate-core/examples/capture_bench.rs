//! F1-9 acceptance bench: real DXGI capture + MJPEG encode numbers.
//!
//! Run on Windows with a desktop that is actually changing (see the animator
//! snippet in `docs/tasks/phase-1.md`):
//!
//! ```text
//! cargo run --release -p deskmate-core --example capture_bench
//! ```
//!
//! Prints, for the primary output:
//! * frames captured in a fixed window, the measured fps, and the average
//!   `next_frame()` wall time (acquire + copy + pack + encode),
//! * encode-only cost for the **real captured content** and for a worst-case
//!   synthetic frame, plus the implied CPU share at 30 fps,
//! * `reinit()` + the first recovered frame (the `ACCESS_LOST` budget is ≤ 1 s).
//!
//! Nothing here is part of the library API; it exists to produce the numbers the
//! acceptance criteria ask for.

#[cfg(windows)]
fn main() {
    windows_impl::run();
}

#[cfg(not(windows))]
fn main() {
    eprintln!("capture_bench only runs on Windows (DXGI).");
}

#[cfg(windows)]
mod windows_impl {
    use std::time::{Duration, Instant};

    use deskmate_core::capture::mjpeg::{encode_bgra, jpeg_dimensions, looks_like_jpeg};
    use deskmate_core::capture::{DEFAULT_JPEG_QUALITY, DxgiCapture, ScreenCapture};

    fn bench_encode(data: &[u8], w: u16, h: u16, reps: u32, label: &str) {
        let mut total = Duration::ZERO;
        let mut bytes = 0usize;
        for _ in 0..reps {
            let t = Instant::now();
            let out = encode_bgra(data, w, h, DEFAULT_JPEG_QUALITY).expect("encode");
            total += t.elapsed();
            bytes = out.len();
        }
        let per = total.as_secs_f64() * 1000.0 / reps as f64;
        let mp = (w as f64 * h as f64) / 1_000_000.0;
        println!(
            "encode {label}: {w}x{h} ({mp:.2} MP) q{DEFAULT_JPEG_QUALITY} -> {per:.1} ms/frame, {} KiB, {:.1} ms/MP, {:.0}% of one core at 30 fps",
            bytes / 1024,
            per / mp,
            per / 33.333 * 100.0
        );
    }

    pub fn run() {
        let mut cap = match DxgiCapture::new_default(0) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("cannot open the primary output: {e}");
                std::process::exit(2);
            }
        };
        let (w, h) = ScreenCapture::size(&cap);
        if let Ok(q) = std::env::var("DESKMATE_BENCH_Q")
            && let Ok(q) = q.parse::<u8>()
        {
            println!("quality override: {q} (was {})", cap.quality());
            cap.set_quality(q);
        }
        println!(
            "output 0: {w}x{h} surface={:?} rotation={:?}",
            cap.surface_size(),
            cap.rotation()
        );

        // ---- 1. capture for 5 s, count real frames --------------------------
        let window = Duration::from_secs(5);
        let started = Instant::now();
        let mut frames = 0u32;
        let mut bytes = 0u64;
        let mut first: Option<deskmate_core::capture::Frame> = None;
        let mut bad = 0u32;
        let mut busy = Duration::ZERO;
        while started.elapsed() < window {
            let t = Instant::now();
            match cap.next_frame() {
                Ok(frame) => {
                    busy += t.elapsed();
                    frames += 1;
                    bytes += frame.data.len() as u64;
                    if !looks_like_jpeg(&frame.data) {
                        bad += 1;
                    }
                    if first.is_none() {
                        first = Some(frame);
                    }
                }
                Err(e) if e.is_timeout() => {}
                Err(e) => {
                    eprintln!("capture error: {e}");
                    std::process::exit(3);
                }
            }
        }
        let elapsed = started.elapsed().as_secs_f64();
        println!(
            "capture: {frames} frames in {elapsed:.2}s -> {:.1} fps, avg {:.1} KiB/frame, bad={bad}",
            frames as f64 / elapsed,
            if frames > 0 {
                bytes as f64 / frames as f64 / 1024.0
            } else {
                0.0
            }
        );
        if frames > 0 {
            println!(
                "next_frame() busy time: {:.1} ms/frame (acquire+copy+pack+encode)",
                busy.as_secs_f64() * 1000.0 / frames as f64
            );
        }
        if let Some(f) = &first {
            println!(
                "first frame: {}x{} codec={} keyframe={} ts_us={} jpeg_dims={:?}",
                f.width,
                f.height,
                f.codec,
                f.keyframe,
                f.ts_us,
                jpeg_dimensions(&f.data)
            );
            if let Some((jw, jh)) = jpeg_dimensions(&f.data) {
                assert_eq!(
                    (jw, jh),
                    (f.width, f.height),
                    "JPEG dimensions must match the frame header"
                );
            }
        }

        // ---- 2a. encode-only on the REAL captured content -------------------
        let real = cap.packed_bgra().to_vec();
        if !real.is_empty() {
            bench_encode(&real, w, h, 30, "real desktop frame");

            // Real 1080p content: nearest-neighbour downscale of the captured
            // desktop so the number is measured, not extrapolated.
            let (dw, dh) = (1920u16, 1080u16);
            let mut small = vec![0u8; dw as usize * dh as usize * 4];
            for y in 0..dh as usize {
                let sy = (y as u64 * h as u64 / dh as u64) as usize;
                for x in 0..dw as usize {
                    let sx = (x as u64 * w as u64 / dw as u64) as usize;
                    let s = (sy * w as usize + sx) * 4;
                    let d = (y * dw as usize + x) * 4;
                    small[d..d + 4].copy_from_slice(&real[s..s + 4]);
                }
            }
            bench_encode(&small, dw, dh, 30, "real content @ 1080p");
        }

        // ---- 2b. worst case: synthetic full-detail 1920x1080 ----------------
        let (bw, bh) = (1920u16, 1080u16);
        let mut packed = vec![0u8; bw as usize * bh as usize * 4];
        let (pixels, _) = packed.as_chunks_mut::<4>();
        for (i, px) in pixels.iter_mut().enumerate() {
            px[0] = (i % 251) as u8;
            px[1] = ((i / 1920) % 256) as u8;
            px[2] = ((i * 7) % 253) as u8;
            px[3] = 255;
        }
        bench_encode(&packed, bw, bh, 30, "synthetic worst case");

        // ---- 3. reinit + first recovered frame latency ----------------------
        let t = Instant::now();
        match cap.reinit() {
            Ok(()) => {}
            Err(e) => {
                eprintln!("reinit failed: {e}");
                std::process::exit(4);
            }
        }
        let reinit_ms = t.elapsed().as_secs_f64() * 1000.0;
        let t2 = Instant::now();
        let mut recovered = None;
        for _ in 0..10 {
            match cap.next_frame() {
                Ok(f) => {
                    recovered = Some(t2.elapsed());
                    let _ = f;
                    break;
                }
                Err(e) if e.is_timeout() => continue,
                Err(e) => {
                    eprintln!("capture after reinit failed: {e}");
                    std::process::exit(5);
                }
            }
        }
        println!(
            "reinit: {reinit_ms:.1} ms + first frame after reinit: {}",
            match recovered {
                Some(d) => format!("{:.1} ms", d.as_secs_f64() * 1000.0),
                None => "no change within 10 * 33 ms (idle desktop)".to_owned(),
            }
        );
        println!(
            "reinit + first frame total: {:.1} ms (budget <= 1000 ms)",
            reinit_ms + recovered.map(|d| d.as_secs_f64() * 1000.0).unwrap_or(0.0)
        );
    }
}
