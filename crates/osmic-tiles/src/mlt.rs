//! MapLibre Tile (MLT) encoder, via `mlt-core`.
//!
//! Each layer's columns are the union of its features' attribute keys
//! (sorted, `class` first), so `--all-tags` output is preserved.

use std::collections::BTreeMap;

use geo_types::{
    Coord, Geometry as GeoGeometry, LineString, MultiLineString, MultiPoint, MultiPolygon, Point,
    Polygon,
};
use mlt_core::encoder::{EncoderConfig, Profile};
use mlt_core::{MltError, PropKind, PropValue, TileLayer as MltLayer};

use crate::encode::{TileEncoder, TileFormat};
use crate::error::TileError;
use crate::model::{AttrValue, GeomType, TileFeature, TileLayer, ring_area2};

/// MapLibre Tile encoder.
#[derive(Debug, Clone, Copy, Default)]
pub struct MltEncoder;

fn ring(points: &[[i32; 2]]) -> LineString<i32> {
    LineString(points.iter().map(|&[x, y]| Coord { x, y }).collect())
}

fn geometry(f: &TileFeature) -> Option<GeoGeometry<i32>> {
    match f.geom_type {
        GeomType::Point => {
            let pts: Vec<Point<i32>> = f
                .parts
                .iter()
                .flatten()
                .map(|&[x, y]| Point::new(x, y))
                .collect();
            match pts.len() {
                0 => None,
                1 => Some(GeoGeometry::Point(pts[0])),
                _ => Some(GeoGeometry::MultiPoint(MultiPoint(pts))),
            }
        }
        GeomType::LineString => {
            let lines: Vec<LineString<i32>> = f
                .parts
                .iter()
                .filter(|p| p.len() >= 2)
                .map(|p| ring(p))
                .collect();
            match lines.len() {
                0 => None,
                1 => lines.into_iter().next().map(GeoGeometry::LineString),
                _ => Some(GeoGeometry::MultiLineString(MultiLineString(lines))),
            }
        }
        GeomType::Polygon => {
            let mut polys: Vec<Polygon<i32>> = Vec::new();
            for part in f.parts.iter().filter(|p| p.len() >= 3) {
                if ring_area2(part) > 0 || polys.is_empty() {
                    polys.push(Polygon::new(ring(part), vec![]));
                } else if let Some(last) = polys.last_mut() {
                    last.interiors_push(ring(part));
                }
            }
            match polys.len() {
                0 => None,
                1 => polys.into_iter().next().map(GeoGeometry::Polygon),
                _ => Some(GeoGeometry::MultiPolygon(MultiPolygon(polys))),
            }
        }
    }
}

/// The MLT column type that holds `v`.
fn natural_kind(v: &AttrValue) -> PropKind {
    match v {
        AttrValue::String(_) => PropKind::Str,
        AttrValue::Float(_) => PropKind::F32,
        AttrValue::Double(_) => PropKind::F64,
        AttrValue::Int(_) => PropKind::I64,
        AttrValue::UInt(_) => PropKind::U64,
        AttrValue::Bool(_) => PropKind::Bool,
    }
}

/// `v` as a value of a column of `kind`: typed when the column has `v`'s
/// own type, text otherwise (see [`column_kinds`]).
fn prop_value(v: &AttrValue, kind: PropKind) -> PropValue {
    match (v, kind) {
        (AttrValue::Float(f), PropKind::F32) => PropValue::F32(Some(*f)),
        (AttrValue::Double(d), PropKind::F64) => PropValue::F64(Some(*d)),
        (AttrValue::Int(i), PropKind::I64) => PropValue::I64(Some(*i)),
        (AttrValue::UInt(u), PropKind::U64) => PropValue::U64(Some(*u)),
        (AttrValue::Bool(b), PropKind::Bool) => PropValue::Bool(Some(*b)),
        _ => PropValue::Str(Some(v.to_string().into())),
    }
}

/// The layer's columns: the union of its features' attribute keys, `class`
/// first and the rest sorted. A column takes its values' type; a key whose
/// values differ in type across the layer becomes a string column, since an
/// MLT column has one type.
fn column_kinds(layer: &TileLayer) -> Vec<(&str, PropKind)> {
    let mut kinds: BTreeMap<&str, PropKind> = BTreeMap::new();
    for (k, v) in layer.features.iter().flat_map(|f| &f.attributes) {
        let kind = natural_kind(v);
        let slot = kinds.entry(k.as_str()).or_insert(kind);
        if *slot != kind {
            *slot = PropKind::Str;
        }
    }
    let class = kinds.remove("class").unwrap_or(PropKind::Str);
    std::iter::once(("class", class)).chain(kinds).collect()
}

impl TileEncoder for MltEncoder {
    fn format(&self) -> TileFormat {
        TileFormat::Mlt
    }

    fn encode(&self, layers: &[TileLayer]) -> Result<Vec<u8>, TileError> {
        let mut out = Vec::new();
        for layer in layers.iter().filter(|l| !l.features.is_empty()) {
            let encode_err = |e: MltError| TileError::Encode {
                tile: format!("layer {}", layer.name),
                message: e.to_string(),
            };
            let columns = column_kinds(layer);

            let mut builder =
                MltLayer::builder(layer.name.as_str(), layer.extent).map_err(encode_err)?;
            let column_keys = columns
                .iter()
                .map(|(name, kind)| builder.add_property(*name, *kind))
                .collect::<Result<Vec<_>, _>>()
                .map_err(encode_err)?;
            for f in &layer.features {
                let Some(geometry) = geometry(f) else {
                    continue;
                };
                let mut row = builder.feature(geometry);
                row.id(f.id);
                for (k, v) in &f.attributes {
                    if let Some(i) = columns.iter().position(|(c, _)| c == k) {
                        row.property(column_keys[i], prop_value(v, columns[i].1))
                            .map_err(encode_err)?;
                    }
                }
                row.finish().map_err(encode_err)?;
            }
            let layer = builder.finish();
            if layer.feature_count() == 0 {
                continue;
            }
            out.extend(
                layer
                    .encode(EncoderConfig::from_profile(Profile::default()))
                    .map_err(encode_err)?,
            );
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_every_geometry_type_with_dynamic_columns() {
        let f = |geom_type, parts: Vec<Vec<[i32; 2]>>, attrs: &[(&str, &str)]| TileFeature {
            id: Some(1),
            geom_type,
            parts,
            attributes: attrs
                .iter()
                .map(|(k, v)| (k.to_string(), AttrValue::from(*v)))
                .collect(),
        };
        let layer = TileLayer {
            name: "test".into(),
            extent: 4096,
            features: vec![
                f(
                    GeomType::Point,
                    vec![vec![[1, 2]]],
                    &[("class", "a"), ("name", "x")],
                ),
                f(
                    GeomType::LineString,
                    vec![vec![[0, 0], [5, 5]]],
                    &[("class", "b"), ("surface", "paved")],
                ),
                f(
                    GeomType::Polygon,
                    vec![
                        vec![[0, 0], [10, 0], [10, 10], [0, 10]],
                        vec![[2, 2], [2, 4], [4, 4], [4, 2]],
                    ],
                    &[("class", "c")],
                ),
            ],
        };
        let bytes = MltEncoder.encode(&[layer]).expect("encodes");

        let mut parser = mlt_core::Parser::default();
        let mut decoder = mlt_core::Decoder::default();
        let layers = parser.parse_layers(&bytes).expect("parses");
        assert_eq!(layers.len(), 1);
        let decoded = layers
            .into_iter()
            .next()
            .and_then(|l| l.into_tile(&mut decoder).expect("decodes"))
            .expect("tag 0x01 layer");
        assert_eq!(decoded.name(), "test");
        assert_eq!(decoded.extent().get(), 4096);
        assert_eq!(decoded.property_names(), ["class", "name", "surface"]);
        assert_eq!(decoded.feature_count(), 3);
        let point = decoded
            .features()
            .iter()
            .find(|f| matches!(f.geometry(), GeoGeometry::Point(_)))
            .expect("point survives");
        assert_eq!(point.id(), Some(1));
        assert_eq!(
            point.properties(),
            [
                PropValue::Str(Some("a".into())),
                PropValue::Str(Some("x".into())),
                PropValue::Str(None),
            ]
        );
        let polygon = decoded
            .features()
            .iter()
            .find_map(|f| match f.geometry() {
                GeoGeometry::Polygon(p) => Some(p),
                _ => None,
            })
            .expect("polygon survives");
        assert_eq!(polygon.interiors().len(), 1);
    }

    #[test]
    fn typed_attributes_get_typed_columns_and_mixed_ones_fall_back_to_text() {
        let f = |attrs: Vec<(&str, AttrValue)>| TileFeature {
            id: None,
            geom_type: GeomType::Point,
            parts: vec![vec![[1, 1]]],
            attributes: attrs.into_iter().map(|(k, v)| (k.to_string(), v)).collect(),
        };
        let layer = TileLayer {
            name: "t".into(),
            extent: 4096,
            features: vec![
                f(vec![
                    ("class", "a".into()),
                    ("lanes", AttrValue::Int(-2)),
                    ("pop", AttrValue::UInt(u64::MAX)),
                    ("w", AttrValue::Float(1.5)),
                    ("area", AttrValue::Double(2.25)),
                    ("oneway", AttrValue::Bool(true)),
                    ("mixed", AttrValue::Int(3)),
                ]),
                f(vec![("oneway", false.into()), ("mixed", "x".into())]),
            ],
        };
        let bytes = MltEncoder.encode(&[layer]).expect("encodes");
        let mut parser = mlt_core::Parser::default();
        let mut decoder = mlt_core::Decoder::default();
        let decoded = parser
            .parse_layers(&bytes)
            .expect("parses")
            .into_iter()
            .next()
            .and_then(|l| l.into_tile(&mut decoder).expect("decodes"))
            .expect("tag 0x01 layer");
        assert_eq!(
            decoded.property_names(),
            ["class", "area", "lanes", "mixed", "oneway", "pop", "w"]
        );
        let features = decoded.features();
        assert_eq!(
            features[0].properties(),
            [
                PropValue::Str(Some("a".into())),
                PropValue::F64(Some(2.25)),
                // The MLT encoder narrows an integer column to the smallest
                // type that holds every value.
                PropValue::I32(Some(-2)),
                PropValue::Str(Some("3".into())),
                PropValue::Bool(Some(true)),
                PropValue::U64(Some(u64::MAX)),
                PropValue::F32(Some(1.5)),
            ]
        );
        assert_eq!(features[1].properties()[4], PropValue::Bool(Some(false)));
        assert_eq!(
            features[1].properties()[3],
            PropValue::Str(Some("x".into()))
        );
    }
}
