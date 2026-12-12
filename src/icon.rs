//! The app icon: `assets/icon.svg`, rasterized at startup with resvg (the
//! same renderer as the canvas), so the SVG is the only source to maintain.

use resvg::{tiny_skia, usvg};

const SVG: &[u8] = include_bytes!("../assets/icon.svg");

/// Straight (not premultiplied) RGBA pixels of the icon, `size` × `size`.
pub fn rgba(size: u32) -> Option<Vec<u8>> {
    let tree =
        usvg::Tree::from_data(SVG, &usvg::Options::default(), &usvg::Resolvers::default()).ok()?;
    let mut pixmap = tiny_skia::Pixmap::new(size, size)?;
    let scale = size as f32 / tree.size().width().max(tree.size().height());
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    Some(
        pixmap
            .pixels()
            .iter()
            .flat_map(|p| {
                let c = p.demultiply();
                [c.red(), c.green(), c.blue(), c.alpha()]
            })
            .collect(),
    )
}

/// Window and Dock icon.
pub fn icon_data(size: u32) -> Option<egui::IconData> {
    Some(egui::IconData {
        rgba: rgba(size)?,
        width: size,
        height: size,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_with_transparent_corners_and_opaque_center() {
        let size = 64;
        let px = rgba(size).expect("icon SVG renders");
        assert_eq!(px.len(), (size * size * 4) as usize);
        let alpha = |x: u32, y: u32| px[((y * size + x) * 4 + 3) as usize];
        assert_eq!(alpha(0, 0), 0, "outside the rounded square");
        assert!(alpha(size / 2, size / 2) > 200, "body is opaque");
    }
}
