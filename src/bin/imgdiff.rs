//! Developer tool: compares two renders of the same size.
//! usage: imgdiff A.png B.png [DIFF.png]

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // imgdiff --montage OUT COLS IMG...: images of equal size in a grid.
    if args.first().map(String::as_str) == Some("--montage") {
        let cols: u32 = args[2].parse().expect("cols");
        let imgs: Vec<_> = args[3..].iter().map(|p| image::open(p).expect("image").to_rgb8()).collect();
        let (w, h) = imgs[0].dimensions();
        let rows = (imgs.len() as u32).div_ceil(cols);
        let mut out = image::RgbImage::new(w * cols + 4 * (cols - 1), h * rows + 4 * (rows - 1));
        for (i, im) in imgs.iter().enumerate() {
            let (cx, cy) = ((i as u32 % cols) * (w + 4), (i as u32 / cols) * (h + 4));
            image::imageops::replace(&mut out, im, cx as i64, cy as i64);
        }
        out.save(&args[1]).expect("write");
        return;
    }
    // imgdiff --crop IN X Y W H SCALE OUT: nearest-neighbour zoom of a region.
    if args.first().map(String::as_str) == Some("--crop") {
        let n = |i: usize| args[i].parse::<u32>().expect("number");
        let img = image::open(&args[1]).expect("image").to_rgb8();
        let (x0, y0, w, h, s) = (n(2), n(3), n(4), n(5), n(6));
        let mut out = image::RgbImage::new(w * s, h * s);
        for (x, y, p) in out.enumerate_pixels_mut() {
            *p = *img.get_pixel((x0 + x / s).min(img.width() - 1), (y0 + y / s).min(img.height() - 1));
        }
        out.save(&args[7]).expect("write");
        return;
    }
    if args.len() < 2 {
        eprintln!("usage: imgdiff A.png B.png [DIFF.png]");
        std::process::exit(2);
    }
    let a = image::open(&args[0]).expect("first image").to_rgb8();
    let b = image::open(&args[1]).expect("second image").to_rgb8();
    assert_eq!(a.dimensions(), b.dimensions(), "sizes differ");
    let (w, h) = a.dimensions();
    let mut diffs: Vec<u8> = Vec::with_capacity((w * h) as usize);
    let mut out = image::RgbImage::new(w, h);
    let mut sum = 0u64;
    for (x, y, pa) in a.enumerate_pixels() {
        let pb = b.get_pixel(x, y);
        let d = (0..3).map(|c| (pa[c] as i32 - pb[c] as i32).unsigned_abs()).max().unwrap() as u8;
        sum += d as u64;
        diffs.push(d);
        let v = (d as u32 * 6).min(255) as u8;
        out.put_pixel(x, y, image::Rgb([v, v / 2, 0]));
    }
    let n = diffs.len();
    let mut sorted = diffs.clone();
    sorted.sort_unstable();
    let over = |t: u8| diffs.iter().filter(|&&d| d > t).count() as f64 / n as f64 * 100.0;
    println!(
        "mean {:.3}  p99 {}  p99.9 {}  max {}  >8: {:.3}%  >32: {:.3}%",
        sum as f64 / n as f64,
        sorted[n * 99 / 100],
        sorted[n * 999 / 1000],
        sorted[n - 1],
        over(8),
        over(32)
    );
    if let Some(p) = args.get(2) {
        out.save(p).expect("write diff");
    }
}
