//! Renders `assets/icon.svg` to a PNG, for packaging (see scripts/bundle-macos.sh).
//!
//! `cargo run --release --example render_icon -- <out.png> <size>`

use resvg::{tiny_skia, usvg};

fn main() {
    let mut args = std::env::args().skip(1);
    let (Some(out), Some(size)) = (args.next(), args.next().and_then(|s| s.parse::<u32>().ok()))
    else {
        eprintln!("usage: render_icon <out.png> <size>");
        std::process::exit(2);
    };
    let svg = include_bytes!("../assets/icon.svg");
    let tree = usvg::Tree::from_data(svg, &usvg::Options::default(), &usvg::Resolvers::default())
        .expect("assets/icon.svg parses");
    let mut pixmap = tiny_skia::Pixmap::new(size, size).expect("non-zero size");
    let scale = size as f32 / tree.size().width().max(tree.size().height());
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    pixmap.save_png(&out).expect("writes the PNG");
}
