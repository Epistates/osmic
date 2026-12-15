//! A view composed from several tiles labels each feature once.

use geo_types::{LineString, Polygon};
use osmic_core::{Geometry, TileCoord, Zoom};
use osmic_render::camera::PixelMapping;
use osmic_render::{RenderFeature, SceneBuilder, SceneGraph, SceneOptions};
use osmic_style::default_style;
use osmic_text::{LabelCandidate, LabelPlacer, Rect, TextEngine};
use osmic_tiles::mvt_decode::DecodedFeature;

/// A park polygon covering `fx0..fx1` of a tile's width (as the tile's
/// buffered, clipped piece of a larger park would).
fn park_piece(tile: TileCoord, id: Option<u64>, fx0: f64, fx1: f64) -> DecodedFeature {
    let bb = tile.bbox();
    let at = |fx: f64, fy: f64| (bb.min_lon + bb.width() * fx, bb.min_lat + bb.height() * fy);
    let ring = LineString::from(vec![
        at(fx0, 0.2),
        at(fx1, 0.2),
        at(fx1, 0.8),
        at(fx0, 0.8),
        at(fx0, 0.2),
    ]);
    let mut f = DecodedFeature::new("leisure", Geometry::Polygon(Polygon::new(ring, vec![])));
    f.class = Some("park".into());
    f.name = Some("Central Park".into());
    f.id = id;
    f
}

/// Both tiles' scenes, composed like `render-static` does, and the labels
/// the placer accepts from them.
fn placed_names(id: Option<u64>) -> usize {
    let style = default_style();
    let builder = SceneBuilder::new(&style);
    let left = TileCoord::new(1309, 3166, Zoom::clamped(14));
    let right = TileCoord::new(1310, 3166, Zoom::clamped(14));
    // One mapping for the whole view; the right tile sits at x = 512..1024.
    let mapping = PixelMapping::for_tile(left);
    let options = SceneOptions::new(14.0, mapping);
    let mut scene = SceneGraph::new(builder.build(&[], &options).background);
    for (clip, piece) in [
        ([0.0, 0.0, 512.0, 512.0], park_piece(left, id, 0.1, 1.0)),
        ([512.0, 0.0, 1024.0, 512.0], park_piece(right, id, 0.0, 0.9)),
    ] {
        scene.append(builder.build(&[piece], &options.clone().with_clip(clip)));
    }
    let labels: Vec<LabelCandidate> = scene
        .layers
        .iter()
        .flat_map(|l| &l.features)
        .filter_map(|f| match f {
            RenderFeature::Label(l) => Some(l.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(labels.len(), 2, "one candidate per tile piece");
    let mut engine =
        TextEngine::with_fonts([include_bytes!("fonts/Cantarell-Regular.ttf").to_vec()])
            .expect("bundled font");
    LabelPlacer::new(Rect::new(0.0, 0.0, 1024.0, 512.0))
        .place(&mut engine, &labels)
        .len()
}

#[test]
fn a_polygon_spanning_two_tiles_is_labelled_once() {
    assert_eq!(placed_names(Some(9)), 1);
}

#[test]
fn features_without_an_id_are_not_deduplicated() {
    assert_eq!(placed_names(None), 2);
}
