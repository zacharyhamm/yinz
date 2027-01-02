//! Independent native payloads. See docs/render-profiling.md for interpretation.

#![forbid(unsafe_code)]

mod frames;

use nix::sys::time::TimeValLike;
use nix::time::{clock_gettime, ClockId};
use std::collections::BTreeMap;
use std::hint::black_box;
use std::time::Instant;
use yinz_runtime::errors::prelude::*;
use zstd::bulk::{Compressor, Decompressor};

fn cpu_ns() -> Result<i64> {
    Ok(clock_gettime(ClockId::CLOCK_PROCESS_CPUTIME_ID)
        .context("read process CPU clock")?
        .num_nanoseconds())
}

// Average over whole traversals of a bucket, amortizing both clock reads.
fn measure(count: usize, mut pass: impl FnMut() -> Result<()>) -> Result<(f64, f64)> {
    let cpu = cpu_ns()?;
    let start = Instant::now();
    let mut runs = 0;
    loop {
        pass()?;
        runs += 1;
        let wall = start.elapsed();
        if wall.as_millis() >= 50 {
            let frames = (count * runs) as f64;
            return Ok((
                wall.as_secs_f64() * 1e6 / frames,
                (cpu_ns()? - cpu) as f64 / 1e3 / frames,
            ));
        }
    }
}

fn report(name: &str, bucket: &str, raw: &[Vec<u8>], level: i32) -> Result<()> {
    let mut encoder = Compressor::new(level).context("create Zstandard encoder")?;
    let mut decoder = Decompressor::new().context("create Zstandard decoder")?;
    let mut compressed = Vec::new();
    let mut expanded = 0;
    let mut saved = 0i64;
    let mut total = 0;
    let mut max_len = 0;
    for bytes in raw {
        let encoded = encoder.compress(bytes).context("compress frame")?;
        let decoded = decoder
            .decompress(&encoded, bytes.len())
            .context("decode frame")?;
        assert_eq!(&decoded, bytes, "{name} level {level}");
        total += bytes.len();
        max_len = max_len.max(bytes.len());
        saved += bytes.len() as i64 - encoded.len() as i64;
        expanded += usize::from(encoded.len() > bytes.len());
        compressed.push(encoded);
    }

    let mut dst = vec![0; zstd::zstd_safe::compress_bound(max_len)];
    let n = raw.len();
    let (ew, ec) = measure(n, || {
        for frame in raw {
            black_box(
                encoder
                    .compress_to_buffer(frame, &mut dst[..])
                    .context("time encode")?,
            );
        }
        Ok(())
    })?;
    let (dw, dc) = measure(n, || {
        for frame in &compressed {
            black_box(
                decoder
                    .decompress_to_buffer(frame, &mut dst[..max_len])
                    .context("time decode")?,
            );
        }
        Ok(())
    })?;
    let cpu = ec + dc;
    let estimate = |kbps: f64| saved as f64 * 8000.0 / kbps / n as f64;
    let (slow, fast) = (estimate(128.), estimate(512.));
    let packed = total as i64 - saved;
    let pct = saved as f64 * 100. / total as f64;
    println!(
        "{name},{bucket},{level},{n},{total},{packed},{saved},{pct:.2},{expanded},\
         {ew:.3},{dw:.3},{ec:.3},{dc:.3},{cpu:.3},{slow:.2},{fast:.2},{:.2},{:.2}",
        slow - cpu,
        fast - cpu
    );
    Ok(())
}

fn main() -> Result<()> {
    let mut groups = BTreeMap::new();
    for (name, bytes) in frames::corpus()? {
        let bucket = match bytes.len() {
            0..=255 => "0-255",
            256..=1023 => "256-1023",
            1024..=16383 => "1024-16383",
            _ => "16384+",
        };
        groups
            .entry((name, bucket))
            .or_insert_with(Vec::new)
            .push(bytes);
    }
    println!(
        "workload,raw_size_B,level,frames,raw_B,zstd_B,saved_B,saved_pct,expanded,\
         enc_wall_us,dec_wall_us,enc_cpu_us,dec_cpu_us,cpu_us,est_saved_128_us,\
         est_saved_512_us,est_minus_cpu_128_us,est_minus_cpu_512_us"
    );
    for ((name, bucket), raw) in groups {
        for level in [-1, 1, 3] {
            report(name, bucket, &raw, level)?;
        }
    }
    Ok(())
}
