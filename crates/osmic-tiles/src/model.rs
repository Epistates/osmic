//! In-memory model of a vector tile in tile-local integer coordinates.
//!
//! This is the common currency of the tile pipeline: the renderer produces
//! [`TileFeature`]s, the generator's external sort stores them, and the
//! MVT/MLT encoders and the MVT decoder consume or produce them.

use std::fmt;

/// A feature attribute value with the type it has in the tile.
///
/// Keeping the type lets style filters compare numbers with numbers and
/// booleans with booleans, as MapLibre does. [`fmt::Display`] gives the
/// value's text (`1.5`, `-3`, `true`).
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum AttrValue {
    /// `string_value`.
    String(String),
    /// `float_value`.
    Float(f32),
    /// `double_value`.
    Double(f64),
    /// `int_value` or `sint_value`.
    Int(i64),
    /// `uint_value`.
    UInt(u64),
    /// `bool_value`.
    Bool(bool),
}

impl AttrValue {
    /// The string, if this is a string value.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s),
            _ => None,
        }
    }

    /// The value as a double, if it is numeric (64-bit integers beyond
    /// 2^53 lose precision, as in JavaScript).
    pub fn as_f64(&self) -> Option<f64> {
        match *self {
            Self::Float(v) => Some(f64::from(v)),
            Self::Double(v) => Some(v),
            Self::Int(v) => Some(v as f64),
            Self::UInt(v) => Some(v as f64),
            Self::String(_) | Self::Bool(_) => None,
        }
    }

    /// The boolean, if this is a boolean value.
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }
}

impl fmt::Display for AttrValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::String(s) => f.write_str(s),
            Self::Float(v) => write!(f, "{v}"),
            Self::Double(v) => write!(f, "{v}"),
            Self::Int(v) => write!(f, "{v}"),
            Self::UInt(v) => write!(f, "{v}"),
            Self::Bool(v) => write!(f, "{v}"),
        }
    }
}

impl From<String> for AttrValue {
    fn from(s: String) -> Self {
        Self::String(s)
    }
}

impl From<&str> for AttrValue {
    fn from(s: &str) -> Self {
        Self::String(s.to_string())
    }
}

impl From<f64> for AttrValue {
    fn from(v: f64) -> Self {
        Self::Double(v)
    }
}

impl From<i64> for AttrValue {
    fn from(v: i64) -> Self {
        Self::Int(v)
    }
}

impl From<bool> for AttrValue {
    fn from(v: bool) -> Self {
        Self::Bool(v)
    }
}

impl From<f32> for AttrValue {
    fn from(v: f32) -> Self {
        Self::Float(v)
    }
}

impl From<i32> for AttrValue {
    fn from(v: i32) -> Self {
        Self::Int(i64::from(v))
    }
}

impl From<u32> for AttrValue {
    fn from(v: u32) -> Self {
        Self::UInt(u64::from(v))
    }
}

impl From<u64> for AttrValue {
    fn from(v: u64) -> Self {
        Self::UInt(v)
    }
}

/// The three vector-tile geometry types.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum GeomType {
    /// One or more points.
    Point = 1,
    /// One or more lines.
    LineString = 2,
    /// One or more polygons, possibly with holes.
    Polygon = 3,
}

impl GeomType {
    /// The type with MVT code `v`, if any.
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::Point),
            2 => Some(Self::LineString),
            3 => Some(Self::Polygon),
            _ => None,
        }
    }
}

/// A feature in tile-local integer coordinates (origin at the tile's
/// top-left corner, y growing downward, `extent` units per tile side;
/// coordinates may lie in the buffer outside `0..extent`).
///
/// `parts` layout by geometry type:
/// - **Point**: one part containing every point.
/// - **LineString**: one part per line (each ≥ 2 points).
/// - **Polygon**: rings without the repeated closing vertex. A ring with
///   positive surveyor-formula area (clockwise on screen) starts a new
///   polygon; negative rings are holes of the preceding exterior — the MVT
///   2.1 convention.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct TileFeature {
    /// Feature id, if any.
    pub id: Option<u64>,
    /// Geometry type of `parts`.
    pub geom_type: GeomType,
    /// Geometry, laid out by type as described above.
    pub parts: Vec<Vec<[i32; 2]>>,
    /// Attribute keys and typed values, in order.
    pub attributes: Vec<(String, AttrValue)>,
}

/// One layer of a tile.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct TileLayer {
    /// Layer name (its id in styles).
    pub name: String,
    /// Coordinate units per tile side.
    pub extent: u32,
    /// The layer's features, in drawing order.
    pub features: Vec<TileFeature>,
}

impl TileFeature {
    /// A feature with the given id, geometry and attributes.
    pub fn new(
        id: Option<u64>,
        geom_type: GeomType,
        parts: Vec<Vec<[i32; 2]>>,
        attributes: Vec<(String, AttrValue)>,
    ) -> Self {
        Self {
            id,
            geom_type,
            parts,
            attributes,
        }
    }
}

impl TileLayer {
    /// A layer named `name` with `extent` units per tile side.
    pub fn new(name: impl Into<String>, extent: u32, features: Vec<TileFeature>) -> Self {
        Self {
            name: name.into(),
            extent,
            features,
        }
    }
}

/// Twice the signed area of an open ring in tile coordinates (surveyor's
/// formula). Positive = exterior in MVT terms.
///
/// Exact for any `i32` coordinates: a single cross product of two `i32`
/// points can reach 2⁶³, so the sum is kept in `i128` (a ring would need
/// more than 2⁶³ vertices to overflow it).
pub fn ring_area2(ring: &[[i32; 2]]) -> i128 {
    let n = ring.len();
    let mut sum = 0i128;
    for i in 0..n {
        let [x0, y0] = ring[i];
        let [x1, y1] = ring[(i + 1) % n];
        sum += i128::from(x0) * i128::from(y1) - i128::from(x1) * i128::from(y0);
    }
    sum
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A ring around the whole `i32` plane, reached in steps a decoder
    /// accepts (each delta fits in `i32`).
    fn huge_ring() -> Vec<[i32; 2]> {
        let m = i32::MAX;
        vec![
            [m, -m],
            [0, -m],
            [-m, -m],
            [-m, 0],
            [-m, m],
            [0, m],
            [m, m],
            [m, 0],
        ]
    }

    #[test]
    fn ring_area_is_exact_at_the_i32_limits() {
        let m = i128::from(i32::MAX);
        // Side 2m, counter-clockwise on screen: negative.
        assert_eq!(ring_area2(&huge_ring()), -2 * (2 * m) * (2 * m));
        let mut reversed = huge_ring();
        reversed.reverse();
        assert_eq!(ring_area2(&reversed), 2 * (2 * m) * (2 * m));
        let corners = [
            [i32::MIN, i32::MIN],
            [i32::MAX, i32::MIN],
            [i32::MAX, i32::MAX],
        ];
        assert!(ring_area2(&corners) > 0);
    }

    #[test]
    fn decoding_a_polygon_at_the_i32_limits_does_not_overflow() {
        use crate::proto::{
            put_bytes_field, put_message, put_varint, put_varint_field, zigzag_encode32,
        };
        let ring = huge_ring();
        let mut geometry = Vec::new();
        let (mut cx, mut cy) = (0i32, 0i32);
        let mut delta = |out: &mut Vec<u8>, [x, y]: [i32; 2]| {
            put_varint(out, u64::from(zigzag_encode32(x - cx)));
            put_varint(out, u64::from(zigzag_encode32(y - cy)));
            (cx, cy) = (x, y);
        };
        put_varint(&mut geometry, 1 | (1 << 3)); // MoveTo(1)
        delta(&mut geometry, ring[0]);
        put_varint(&mut geometry, 2 | ((ring.len() as u64 - 1) << 3)); // LineTo
        for &p in &ring[1..] {
            delta(&mut geometry, p);
        }
        put_varint(&mut geometry, 7 | (1 << 3)); // ClosePath
        let mut tile = Vec::new();
        put_message(&mut tile, 3, |layer| {
            put_varint_field(layer, 15, 2);
            put_bytes_field(layer, 1, b"huge");
            put_message(layer, 2, |f| {
                put_varint_field(f, 3, GeomType::Polygon as u64);
                put_bytes_field(f, 4, &geometry);
            });
            put_varint_field(layer, 5, 4096);
        });
        let layers = crate::mvt_decode::decode_layers(&tile).expect("valid tile");
        assert_eq!(layers[0].features[0].parts, [ring]);
        let features = crate::mvt_decode::decode_tile(
            &tile,
            osmic_core::TileCoord::new(0, 0, osmic_core::Zoom::MIN),
        )
        .expect("valid tile");
        assert_eq!(features.len(), 1);
    }

    #[test]
    fn ring_area_sign_follows_mvt_convention() {
        // Clockwise on screen (y down) → positive.
        let exterior = [[0, 0], [10, 0], [10, 10], [0, 10]];
        assert!(ring_area2(&exterior) > 0);
        let mut hole = exterior;
        hole.reverse();
        assert!(ring_area2(&hole) < 0);
    }
}
