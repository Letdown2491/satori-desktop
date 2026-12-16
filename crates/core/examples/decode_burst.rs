//! Memory probe for #106: many cached photos requested at once, as when the
//! UI cache evicts a feed's pictures and they all come back from disk.
//! Seeds a throwaway media cache with large JPEGs, asks `fetch_image` for
//! every one together, and prints the peak memory and threads.
//!
//!   cargo run --release -p satori-core --example decode_burst [count] [megapixels]
use std::time::Duration;

// The app's allocator, so retained memory matches what Satori would keep.
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn status(field: &str) -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .unwrap_or_default()
        .lines()
        .find(|l| l.starts_with(field))
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() {
    let mut args = std::env::args().skip(1);
    let count: usize = args.next().and_then(|a| a.parse().ok()).unwrap_or(40);
    let mp: u32 = args.next().and_then(|a| a.parse().ok()).unwrap_or(12);
    let dir = std::env::temp_dir().join(format!("satori-burst-{}", std::process::id()));
    // SAFETY: set before any thread reads the environment.
    unsafe { std::env::set_var("XDG_DATA_HOME", &dir) };
    let cache = satori_core::config::media_cache_dir();
    std::fs::create_dir_all(&cache).unwrap();

    // One photo-like JPEG (gradients plus noise), stored under each URL's key.
    let w = ((mp as f64 * 1e6 * 4.0 / 3.0).sqrt()) as u32;
    let h = w * 3 / 4;
    let mut seed = 0x9e3779b9u32;
    let img = image::RgbImage::from_fn(w, h, |x, y| {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        let n = (seed & 0x1f) as u8;
        image::Rgb([(x * 255 / w) as u8 ^ n, (y * 255 / h) as u8 ^ n, n])
    });
    let mut jpeg = Vec::new();
    image::DynamicImage::ImageRgb8(img)
        .write_to(
            &mut std::io::Cursor::new(&mut jpeg),
            image::ImageFormat::Jpeg,
        )
        .unwrap();
    let urls: Vec<String> = (0..count)
        .map(|i| format!("https://burst.example.com/{i}.jpg"))
        .collect();
    for u in &urls {
        std::fs::write(cache.join(satori_core::media::cache_key(u)), &jpeg).unwrap();
    }
    drop(jpeg);
    let base_rss = status("VmRSS:") / 1024;

    for pass in ["first look", "second look"] {
        // Reset the peak RSS counter (Linux 4.0+) so each pass reports its own.
        let _ = std::fs::write("/proc/self/clear_refs", "5");
        PEAK_THREADS.store(0, std::sync::atomic::Ordering::Relaxed);
        let sampler = tokio::spawn(async {
            loop {
                PEAK_THREADS.fetch_max(status("Threads:"), std::sync::atomic::Ordering::Relaxed);
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        });
        let started = std::time::Instant::now();
        let jobs: Vec<_> = urls
            .iter()
            .cloned()
            .map(|u| tokio::spawn(async move { satori_core::media::fetch_image(&u).await.is_ok() }))
            .collect();
        let mut ok = 0;
        for j in jobs {
            ok += j.await.unwrap_or(false) as usize;
        }
        sampler.abort();
        println!(
            "{pass}: {count} cached {w}x{h} photos at once, {ok} decoded in {:.1}s; RSS before {base_rss} MiB, peak {} MiB; peak threads {}",
            started.elapsed().as_secs_f32(),
            status("VmHWM:") / 1024,
            PEAK_THREADS.load(std::sync::atomic::Ordering::Relaxed),
        );
        // Give the display-copy writes a moment to land.
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    let _ = std::fs::remove_dir_all(&dir);
}

static PEAK_THREADS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
