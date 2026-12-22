fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/fileshelf.svg");

    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let out_dir = std::path::PathBuf::from(
            std::env::var_os("OUT_DIR").expect("OUT_DIR not set"),
        );
        let ico_path = out_dir.join("fileshelf.ico");
        let bgra_path = out_dir.join("fileshelf_128.bgra");
        build_ico("assets/fileshelf.svg", &ico_path, &bgra_path);

        let mut res = winresource::WindowsResource::new();
        res.set_icon(ico_path.to_str().expect("non-UTF-8 OUT_DIR"))
            .set("ProductName", "Fileshelf")
            .set("FileDescription", "Fileshelf")
            .set("OriginalFilename", "fileshelf.exe")
            .set("InternalName", "fileshelf");
        if let Err(e) = res.compile() {
            panic!("failed to compile Windows resource: {e}");
        }
    }
}

#[cfg(windows)]
fn build_ico(svg_path: &str, ico_path: &std::path::Path, bgra_path: &std::path::Path) {
    let svg_data = std::fs::read(svg_path)
        .unwrap_or_else(|e| panic!("failed to read {svg_path}: {e}"));
    let tree = resvg::usvg::Tree::from_data(
        &svg_data,
        &resvg::usvg::Options::default(),
        &resvg::usvg::Resolvers::default(),
    )
    .unwrap_or_else(|e| panic!("failed to parse {svg_path}: {e}"));
    let svg_w = tree.size().width();
    let svg_h = tree.size().height();

    const SIZES: &[u32] = &[16, 24, 32, 48, 64, 128, 256];
    let mut frames: Vec<(u32, Vec<u8>)> = Vec::with_capacity(SIZES.len());
    for &size in SIZES {
        let mut pixmap = resvg::tiny_skia::Pixmap::new(size, size)
            .expect("invalid icon size");
        let scale = (size as f32 / svg_w).min(size as f32 / svg_h);
        let tx = (size as f32 - svg_w * scale) * 0.5;
        let ty = (size as f32 - svg_h * scale) * 0.5;
        let transform = resvg::tiny_skia::Transform::from_scale(scale, scale)
            .post_translate(tx, ty);
        resvg::render(&tree, transform, &mut pixmap.as_mut());
        if size == 128 {
            // Unpremultiply tiny_skia RGBA and swap R/B to BGRA for GPUI RenderImage.
            let mut bgra = Vec::with_capacity(pixmap.data().len());
            for px in pixmap.data().chunks_exact(4) {
                let a = px[3];
                if a == 0 {
                    bgra.extend_from_slice(&[0, 0, 0, 0]);
                } else if a == 255 {
                    bgra.extend_from_slice(&[px[2], px[1], px[0], 255]);
                } else {
                    let r = ((px[0] as u16 * 255 + (a as u16 / 2)) / a as u16).min(255) as u8;
                    let g = ((px[1] as u16 * 255 + (a as u16 / 2)) / a as u16).min(255) as u8;
                    let b = ((px[2] as u16 * 255 + (a as u16 / 2)) / a as u16).min(255) as u8;
                    bgra.extend_from_slice(&[b, g, r, a]);
                }
            }
            std::fs::write(bgra_path, bgra)
                .unwrap_or_else(|e| panic!("failed to write {}: {e}", bgra_path.display()));
        }
        let png = pixmap.encode_png().expect("failed to encode icon PNG");
        frames.push((size, png));
    }

    // Write standard ICO header + PNG-encoded frames (supported by Windows Vista+ and rc.exe).
    let mut ico = Vec::new();
    ico.extend_from_slice(&0u16.to_le_bytes()); // reserved
    ico.extend_from_slice(&1u16.to_le_bytes()); // type = ICO
    ico.extend_from_slice(&(frames.len() as u16).to_le_bytes());

    let mut offset = (6 + 16 * frames.len()) as u32;
    for (size, png) in &frames {
        let dim = if *size >= 256 { 0u8 } else { *size as u8 };
        ico.push(dim); // width (0 = 256)
        ico.push(dim); // height (0 = 256)
        ico.push(0); // color count
        ico.push(0); // reserved
        ico.extend_from_slice(&1u16.to_le_bytes()); // color planes
        ico.extend_from_slice(&32u16.to_le_bytes()); // bits per pixel
        ico.extend_from_slice(&(png.len() as u32).to_le_bytes());
        ico.extend_from_slice(&offset.to_le_bytes());
        offset += png.len() as u32;
    }
    for (_, png) in &frames {
        ico.extend_from_slice(png);
    }

    std::fs::write(ico_path, ico)
        .unwrap_or_else(|e| panic!("failed to write {}: {e}", ico_path.display()));
}
