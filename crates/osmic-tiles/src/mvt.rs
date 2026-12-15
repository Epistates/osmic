//! Mapbox Vector Tile 2.1 encoder.
//!
//! Encodes [`TileLayer`]s whose features are already clipped, quantised
//! and wound per the spec (see [`crate::model::TileFeature`]). Keys and
//! values are deduplicated per layer; geometry uses the standard
//! MoveTo/LineTo/ClosePath command stream with the cursor carried across
//! parts, and rings are written without their closing vertex.

use std::collections::HashMap;

use crate::model::{AttrValue, GeomType, TileFeature, TileLayer, ring_area2};
use crate::proto::{
    put_bytes_field, put_message, put_packed_varints, put_varint_field, zigzag_encode32,
    zigzag_encode64,
};

const CMD_MOVE_TO: u32 = 1;
const CMD_LINE_TO: u32 = 2;
const CMD_CLOSE_PATH: u32 = 7;

fn command(id: u32, count: usize) -> u64 {
    u64::from((id & 0x7) | ((count as u32) << 3))
}

/// Append the MVT geometry command stream for `feature` to `out`.
pub fn encode_geometry(feature: &TileFeature, out: &mut Vec<u64>) {
    let (mut cx, mut cy) = (0i32, 0i32);
    let mut point = |out: &mut Vec<u64>, [x, y]: [i32; 2]| {
        out.push(u64::from(zigzag_encode32(x.wrapping_sub(cx))));
        out.push(u64::from(zigzag_encode32(y.wrapping_sub(cy))));
        (cx, cy) = (x, y);
    };
    match feature.geom_type {
        GeomType::Point => {
            let count: usize = feature.parts.iter().map(Vec::len).sum();
            if count == 0 {
                return;
            }
            out.push(command(CMD_MOVE_TO, count));
            for &p in feature.parts.iter().flatten() {
                point(out, p);
            }
        }
        GeomType::LineString | GeomType::Polygon => {
            let polygon = feature.geom_type == GeomType::Polygon;
            let min = if polygon { 3 } else { 2 };
            // A polygon whose exterior is too short to draw is dropped with
            // its holes; written alone they would attach to the previous
            // polygon. A ring too short to have an area counts as an
            // exterior.
            let mut skipping = false;
            for part in &feature.parts {
                if polygon {
                    if part.len() < min {
                        skipping = true;
                        continue;
                    }
                    if ring_area2(part) < 0 {
                        if skipping {
                            continue;
                        }
                    } else {
                        skipping = false;
                    }
                } else if part.len() < min {
                    continue;
                }
                out.push(command(CMD_MOVE_TO, 1));
                point(out, part[0]);
                out.push(command(CMD_LINE_TO, part.len() - 1));
                for &p in &part[1..] {
                    point(out, p);
                }
                if polygon {
                    out.push(command(CMD_CLOSE_PATH, 1));
                }
            }
        }
    }
}

/// What makes two attribute values the same entry in a layer's value table:
/// the same type and the same bits (so `0.0` and `-0.0`, or two NaNs with
/// different payloads, stay distinct and round-trip exactly).
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum ValueKey<'a> {
    String(&'a str),
    Float(u32),
    Double(u64),
    Int(i64),
    UInt(u64),
    Bool(bool),
}

impl<'a> ValueKey<'a> {
    fn of(v: &'a AttrValue) -> Self {
        match v {
            AttrValue::String(s) => Self::String(s),
            AttrValue::Float(f) => Self::Float(f.to_bits()),
            AttrValue::Double(d) => Self::Double(d.to_bits()),
            AttrValue::Int(i) => Self::Int(*i),
            AttrValue::UInt(u) => Self::UInt(*u),
            AttrValue::Bool(b) => Self::Bool(*b),
        }
    }
}

/// Append a `Value` message (MVT 2.1 §4.4.2) for `v` to `out`.
fn put_value(out: &mut Vec<u8>, v: ValueKey<'_>) {
    match v {
        ValueKey::String(s) => put_bytes_field(out, 1, s.as_bytes()),
        ValueKey::Float(bits) => {
            out.push((2 << 3) | 5);
            out.extend_from_slice(&bits.to_le_bytes());
        }
        ValueKey::Double(bits) => {
            out.push((3 << 3) | 1);
            out.extend_from_slice(&bits.to_le_bytes());
        }
        // `sint_value`: zigzag keeps small negatives short.
        ValueKey::Int(i) => put_varint_field(out, 6, zigzag_encode64(i)),
        ValueKey::UInt(u) => put_varint_field(out, 5, u),
        ValueKey::Bool(b) => put_varint_field(out, 7, u64::from(b)),
    }
}

/// Encode layers into an MVT tile. Empty layers are omitted; returns an
/// empty vector if nothing remains.
pub fn encode_tile(layers: &[TileLayer]) -> Vec<u8> {
    let mut tile = Vec::new();
    let mut geometry = Vec::new();
    for layer in layers {
        // Encode the geometries first: a layer whose features all encode to
        // nothing is omitted, as the MLT encoder does.
        geometry.clear();
        let mut encoded: Vec<(&TileFeature, std::ops::Range<usize>)> =
            Vec::with_capacity(layer.features.len());
        for f in &layer.features {
            let start = geometry.len();
            encode_geometry(f, &mut geometry);
            if geometry.len() > start {
                encoded.push((f, start..geometry.len()));
            }
        }
        if encoded.is_empty() {
            continue;
        }
        put_message(&mut tile, 3, |buf| {
            put_varint_field(buf, 15, 2); // version
            put_bytes_field(buf, 1, layer.name.as_bytes());
            let mut keys: Vec<&str> = Vec::new();
            let mut values: Vec<ValueKey<'_>> = Vec::new();
            let mut key_index: HashMap<&str, u32> = HashMap::new();
            let mut value_index: HashMap<ValueKey<'_>, u32> = HashMap::new();
            for (f, span) in &encoded {
                let mut tags = Vec::with_capacity(f.attributes.len() * 2);
                for (k, v) in &f.attributes {
                    let ki = *key_index.entry(k).or_insert_with(|| {
                        keys.push(k);
                        keys.len() as u32 - 1
                    });
                    let value = ValueKey::of(v);
                    let vi = *value_index.entry(value).or_insert_with(|| {
                        values.push(value);
                        values.len() as u32 - 1
                    });
                    tags.push(u64::from(ki));
                    tags.push(u64::from(vi));
                }
                put_message(buf, 2, |fb| {
                    if let Some(id) = f.id {
                        put_varint_field(fb, 1, id);
                    }
                    put_packed_varints(fb, 2, tags);
                    put_varint_field(fb, 3, f.geom_type as u64);
                    put_packed_varints(fb, 4, geometry[span.clone()].iter().copied());
                });
            }
            for k in keys {
                put_bytes_field(buf, 3, k.as_bytes());
            }
            for v in values {
                put_message(buf, 4, |vb| put_value(vb, v));
            }
            put_varint_field(buf, 5, u64::from(layer.extent));
        });
    }
    tile
}

#[cfg(test)]
mod tests {
    use super::*;

    fn point(parts: Vec<Vec<[i32; 2]>>) -> TileFeature {
        TileFeature {
            id: None,
            geom_type: GeomType::Point,
            parts,
            attributes: vec![],
        }
    }

    #[test]
    fn known_geometry_encodings_from_the_spec() {
        // MVT 2.1 spec §4.3.5 examples.
        let mut g = Vec::new();
        encode_geometry(&point(vec![vec![[25, 17]]]), &mut g);
        assert_eq!(g, [9, 50, 34]);

        g.clear();
        encode_geometry(&point(vec![vec![[5, 7], [3, 2]]]), &mut g);
        assert_eq!(g, [17, 10, 14, 3, 9]);

        let line = TileFeature {
            geom_type: GeomType::LineString,
            ..point(vec![vec![[2, 2], [2, 10], [10, 10]]])
        };
        g.clear();
        encode_geometry(&line, &mut g);
        assert_eq!(g, [9, 4, 4, 18, 0, 16, 16, 0]);

        let polygon = TileFeature {
            geom_type: GeomType::Polygon,
            ..point(vec![vec![[3, 6], [8, 12], [20, 34]]])
        };
        g.clear();
        encode_geometry(&polygon, &mut g);
        assert_eq!(g, [9, 6, 12, 18, 10, 12, 24, 44, 15]);
    }

    #[test]
    fn cursor_carries_across_parts() {
        // Spec §4.3.5.4 multilinestring example.
        let f = TileFeature {
            geom_type: GeomType::LineString,
            ..point(vec![vec![[2, 2], [2, 10], [10, 10]], vec![[1, 1], [3, 5]]])
        };
        let mut g = Vec::new();
        encode_geometry(&f, &mut g);
        assert_eq!(g, [9, 4, 4, 18, 0, 16, 16, 0, 9, 17, 17, 10, 4, 8]);
    }

    #[test]
    fn keys_and_values_are_deduplicated() {
        let f = |name: &str| TileFeature {
            id: Some(1),
            attributes: vec![
                ("class".into(), "cafe".into()),
                ("name".into(), name.into()),
            ],
            ..point(vec![vec![[1, 1]]])
        };
        let tile = encode_tile(&[TileLayer {
            name: "amenity".into(),
            extent: 4096,
            features: vec![f("A"), f("B"), f("A")],
        }]);
        let layers = crate::mvt_decode::decode_layers(&tile).expect("valid");
        assert_eq!(layers.len(), 1);
        assert_eq!(layers[0].features.len(), 3);
        let tables = crate::mvt_decode::layer_tables(&tile).expect("valid");
        assert_eq!(tables[0].keys, ["class", "name"]);
        assert_eq!(tables[0].values, ["cafe", "A", "B"]);
    }

    #[test]
    fn typed_values_round_trip_and_are_deduplicated_by_type() {
        let values = [
            AttrValue::String("1".into()),
            AttrValue::Int(1),
            AttrValue::Int(-3),
            AttrValue::Int(i64::MIN),
            AttrValue::UInt(1),
            AttrValue::UInt(u64::MAX),
            AttrValue::Float(1.5),
            AttrValue::Double(1.0),
            AttrValue::Double(-0.0),
            AttrValue::Bool(true),
            AttrValue::Bool(false),
        ];
        let feature = |attrs: Vec<(String, AttrValue)>| TileFeature {
            attributes: attrs,
            ..point(vec![vec![[1, 1]]])
        };
        let named = |vs: &[AttrValue]| {
            vs.iter()
                .enumerate()
                .map(|(i, v)| (format!("k{i}"), v.clone()))
                .collect::<Vec<_>>()
        };
        let tile = encode_tile(&[TileLayer {
            name: "t".into(),
            extent: 4096,
            // The second feature repeats every value: no new table entries.
            features: vec![feature(named(&values)), feature(named(&values))],
        }]);
        let layers = crate::mvt_decode::decode_layers(&tile).expect("valid");
        for f in &layers[0].features {
            assert_eq!(f.attributes, named(&values));
        }
        let tables = crate::mvt_decode::layer_tables(&tile).expect("valid");
        assert_eq!(tables[0].values.len(), values.len(), "one entry per type");
    }

    #[test]
    fn numeric_and_boolean_values_use_their_mvt_types() {
        let mut out = Vec::new();
        put_value(&mut out, ValueKey::of(&AttrValue::Int(-3)));
        assert_eq!(out, [(6 << 3), 5], "sint_value, zigzag");
        out.clear();
        put_value(&mut out, ValueKey::of(&AttrValue::UInt(7)));
        assert_eq!(out, [(5 << 3), 7], "uint_value");
        out.clear();
        put_value(&mut out, ValueKey::of(&AttrValue::Bool(true)));
        assert_eq!(out, [(7 << 3), 1], "bool_value");
        out.clear();
        put_value(&mut out, ValueKey::of(&AttrValue::Float(1.5)));
        assert_eq!(out[0], (2 << 3) | 5, "float_value, fixed32");
        out.clear();
        put_value(&mut out, ValueKey::of(&AttrValue::Double(1.5)));
        assert_eq!(out[0], (3 << 3) | 1, "double_value, fixed64");
    }

    #[test]
    fn a_short_exterior_takes_its_holes_with_it() {
        // Square exterior (positive area), then a degenerate polygon with a
        // hole, then another square.
        let square = |o: i32| vec![[o, o], [o + 10, o], [o + 10, o + 10], [o, o + 10]];
        let hole = |o: i32| {
            let mut h = vec![
                [o + 2, o + 2],
                [o + 4, o + 2],
                [o + 4, o + 4],
                [o + 2, o + 4],
            ];
            h.reverse();
            h
        };
        assert!(ring_area2(&square(0)) > 0 && ring_area2(&hole(0)) < 0);
        let polygon = |parts| TileFeature {
            geom_type: GeomType::Polygon,
            ..point(parts)
        };
        let with = polygon(vec![
            square(0),
            vec![[50, 50], [60, 60]],
            hole(50),
            square(100),
        ]);
        let without = polygon(vec![square(0), square(100)]);
        let (mut a, mut b) = (Vec::new(), Vec::new());
        encode_geometry(&with, &mut a);
        encode_geometry(&without, &mut b);
        assert_eq!(a, b);
    }

    #[test]
    fn layers_whose_features_all_encode_to_nothing_are_omitted() {
        let degenerate = TileFeature {
            geom_type: GeomType::LineString,
            ..point(vec![vec![[1, 1]]])
        };
        assert!(
            encode_tile(&[TileLayer {
                name: "x".into(),
                extent: 4096,
                features: vec![degenerate.clone()]
            }])
            .is_empty()
        );
        let tile = encode_tile(&[
            TileLayer {
                name: "x".into(),
                extent: 4096,
                features: vec![degenerate],
            },
            TileLayer {
                name: "y".into(),
                extent: 4096,
                features: vec![point(vec![vec![[1, 1]]])],
            },
        ]);
        let layers = crate::mvt_decode::decode_layers(&tile).expect("valid");
        assert_eq!(layers.len(), 1);
        assert_eq!(layers[0].name, "y");
    }

    #[test]
    fn empty_layers_are_omitted() {
        assert!(
            encode_tile(&[TileLayer {
                name: "x".into(),
                extent: 4096,
                features: vec![]
            }])
            .is_empty()
        );
    }
}
