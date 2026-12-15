//! Feature layers ([`Layer`]) and sets of enabled layers ([`LayerSet`]).

use std::fmt;
use std::str::FromStr;

/// A feature layer. Each classified feature belongs to exactly one layer,
/// which becomes its vector-tile layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u8)]
#[non_exhaustive]
pub enum Layer {
    /// Roads and paths (`highway=*`).
    Highway,
    /// Buildings (`building=*`).
    Building,
    /// Waterways and water bodies (`waterway=*`, `water=*`, `natural=water`).
    Water,
    /// Land cover and natural features (`natural=*`).
    Natural,
    /// Land use (`landuse=*`).
    Landuse,
    /// Railways (`railway=*`).
    Railway,
    /// Amenities (`amenity=*`).
    Amenity,
    /// Leisure facilities (`leisure=*`).
    Leisure,
    /// Administrative and protected-area boundaries (`boundary=*`).
    Boundary,
    /// Settlements and localities (`place=*`).
    Place,
    /// Shops (`shop=*`).
    Shop,
    /// Tourism (`tourism=*`).
    Tourism,
    /// Offices (`office=*`).
    Office,
    /// Healthcare (`healthcare=*`).
    Healthcare,
    /// Crafts and trades (`craft=*`).
    Craft,
    /// Historic sites (`historic=*`).
    Historic,
    /// Clubs (`club=*`).
    Club,
    /// Emergency facilities (`emergency=*`).
    Emergency,
    /// Education (`education=*`).
    Education,
}

impl Layer {
    /// Every layer, in a stable order.
    ///
    /// A slice, not an array, so adding a layer does not change its type.
    pub const ALL: &'static [Layer] = &[
        Self::Highway,
        Self::Building,
        Self::Water,
        Self::Natural,
        Self::Landuse,
        Self::Railway,
        Self::Amenity,
        Self::Leisure,
        Self::Boundary,
        Self::Place,
        Self::Shop,
        Self::Tourism,
        Self::Office,
        Self::Healthcare,
        Self::Craft,
        Self::Historic,
        Self::Club,
        Self::Emergency,
        Self::Education,
    ];

    /// The layer's name (also its vector-tile layer id).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Highway => "highway",
            Self::Building => "building",
            Self::Water => "water",
            Self::Natural => "natural",
            Self::Landuse => "landuse",
            Self::Railway => "railway",
            Self::Amenity => "amenity",
            Self::Leisure => "leisure",
            Self::Boundary => "boundary",
            Self::Place => "place",
            Self::Shop => "shop",
            Self::Tourism => "tourism",
            Self::Office => "office",
            Self::Healthcare => "healthcare",
            Self::Craft => "craft",
            Self::Historic => "historic",
            Self::Club => "club",
            Self::Emergency => "emergency",
            Self::Education => "education",
        }
    }

    /// The layer named `name`, without allocating on a miss (unlike
    /// [`FromStr`], whose error lists the available layers).
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|l| l.as_str() == name)
    }

    const fn bit(self) -> u64 {
        1 << self as u8
    }
}

impl fmt::Display for Layer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Error for an unrecognised layer name.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown layer '{name}' (available: {})", LayerSet::all())]
#[non_exhaustive]
pub struct UnknownLayer {
    /// The name that matched no layer.
    pub name: String,
}

impl FromStr for Layer {
    type Err = UnknownLayer;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::from_name(s).ok_or_else(|| UnknownLayer {
            name: s.to_string(),
        })
    }
}

/// A set of enabled layers (bitset).
///
/// The set holds up to 64 layers; a compile-time check fails the build if
/// [`Layer::ALL`] ever outgrows that.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LayerSet(u64);

const _: () = assert!(Layer::ALL.len() <= u64::BITS as usize);

impl LayerSet {
    /// Every layer.
    pub const fn all() -> Self {
        Self(u64::MAX >> (u64::BITS as usize - Layer::ALL.len()))
    }

    /// No layers.
    pub const fn none() -> Self {
        Self(0)
    }

    /// Whether `layer` is enabled.
    pub const fn contains(self, layer: Layer) -> bool {
        self.0 & layer.bit() != 0
    }

    /// Enable `layer`.
    pub fn insert(&mut self, layer: Layer) {
        self.0 |= layer.bit();
    }

    /// Disable `layer`.
    pub fn remove(&mut self, layer: Layer) {
        self.0 &= !layer.bit();
    }

    /// Whether no layer is enabled.
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Enabled layers in [`Layer::ALL`] order.
    pub fn iter(self) -> impl Iterator<Item = Layer> {
        Layer::ALL
            .iter()
            .copied()
            .filter(move |l| self.contains(*l))
    }

    /// Parse a comma-separated list of layer names (whitespace ignored).
    /// Empty input, or input of only commas, yields an empty set.
    ///
    /// # Errors
    ///
    /// [`UnknownLayer`] for the first name that is not a [`Layer`].
    pub fn from_names(input: &str) -> Result<Self, UnknownLayer> {
        let mut set = Self::none();
        for name in input.split(',').map(str::trim).filter(|n| !n.is_empty()) {
            set.insert(name.parse()?);
        }
        Ok(set)
    }
}

impl Default for LayerSet {
    fn default() -> Self {
        Self::all()
    }
}

impl FromIterator<Layer> for LayerSet {
    fn from_iter<I: IntoIterator<Item = Layer>>(iter: I) -> Self {
        let mut set = Self::none();
        for l in iter {
            set.insert(l);
        }
        set
    }
}

impl fmt::Display for LayerSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut first = true;
        for l in self.iter() {
            if !first {
                f.write_str(",")?;
            }
            f.write_str(l.as_str())?;
            first = false;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_and_none() {
        for l in Layer::ALL.iter().copied() {
            assert!(LayerSet::all().contains(l));
            assert!(!LayerSet::none().contains(l));
        }
        assert_eq!(LayerSet::all().iter().count(), Layer::ALL.len());
    }

    #[test]
    fn names_round_trip() {
        for l in Layer::ALL.iter().copied() {
            assert_eq!(l.as_str().parse::<Layer>(), Ok(l));
            assert_eq!(Layer::from_name(l.as_str()), Some(l));
        }
        assert_eq!(Layer::from_name("waterway"), None);
        let set = LayerSet::from_names(" amenity, shop ,tourism,").expect("valid");
        assert_eq!(set.to_string(), "amenity,shop,tourism");
        assert_eq!(
            LayerSet::from_names(&LayerSet::all().to_string()),
            Ok(LayerSet::all())
        );
    }

    #[test]
    fn unknown_name_lists_available_layers() {
        let err = LayerSet::from_names("amenity,bogus").unwrap_err();
        assert_eq!(err.name, "bogus");
        assert!(err.to_string().contains("education"));
    }
}
