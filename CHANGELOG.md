# Changelog

All notable changes to this project are documented here.

## Unreleased (0.3.0)

API cleanup that needs a minor version. Each break below has a migration
note.

### Breaking

- `osmic-tiles`: tile attributes are typed. `TileFeature.attributes`,
  `TileFeature::new` and `Renderer::attributes` use
  `Vec<(String, AttrValue)>`, and `RenderedFeature.attributes` is
  `&[(String, AttrValue)]`. Strings convert with `.into()`; build numbers
  and booleans with `AttrValue::Int(..)` and the like. `TileFeature` and
  `TileLayer` are `PartialEq` only (no `Eq`), since values can be floats.
- `osmic-app`: `App::set_runner` needs a `Send` runner. In return `App`
  is `Send` and can be built on one thread and run on another.
- `osmic-style`: `Style::from_json_lenient` and `from_value_lenient`
  return `Vec<StyleWarning>`. Each warning carries the layer id, if any;
  `warning.error` is the old value.
- `osmic-style`: `StyleOptions` is `#[non_exhaustive]`; build it with
  `StyleOptions::new`.
- `osmic-repl`: `ReplicationState`, `Change`, `Member` and the
  `Element::{Node, Way, Relation}` variants are `#[non_exhaustive]`. Build
  them with `ReplicationState::new`/`with_timestamp`, `Change::new`,
  `Member::new` and `Element::{node, way, relation, with_meta}`, and add
  `..` to patterns.
- `osmic-repl`: `ReplicationState.timestamp` is `Option<jiff::Timestamp>`,
  checked when the state file is parsed, instead of a string.
- `osmic-repl`: `changeset::SortKey` is private.
  `ReplError::UnsupportedInput.reason` is `Cow<'static, str>`.
- `osmic-osm`: `#[non_exhaustive]` on `PbfHeader`, `ElementMeta`,
  `MemberWay`, `Feature`, `FeatureKind`, `WaterKind`, every `*Kind` enum,
  `Layer`, `RunOutput`, `ProcessedData`, `NodeScan`, `RelationRecord`,
  `RelationMember`, `AssemblyReport`, `Classified` and `FilterParseError`.
  Build them with `ElementMeta::new`, `MemberWay::new` and `Feature::new`,
  and give matches on the enums a wildcard arm.
- `osmic-osm`: `Layer::ALL` is `&'static [Layer]` instead of
  `[Layer; 19]`, so adding a layer is no longer a break.
- `osmic-osm`: removed `WaterKind::Wetland`, `WaterKind::Coastline` and
  `NaturalKind::Water`. The classifier never produced them: `natural=water`
  is `WaterKind::Lake`, and wetland and coastline are `NaturalKind`.
  `NaturalKind::from_tag_value("water")` is now `Other`.
- `osmic-index`: `NodeIndex` is `#[non_exhaustive]`.

### Changed

- `mvt_decode::decode_layers` keeps attribute types instead of turning
  every value into text.
- MVT and MLT encoders write numeric and boolean attributes with their own
  types (`sint_value`, `uint_value`, `float_value`, `double_value`,
  `bool_value`; typed MLT columns). The generator still emits strings, so
  its tiles are unchanged.
- `LayerSet` holds up to 64 layers (was 32).

## 0.2.1 - 2026-12-15

Fixes and hardening from the post-release audit. No public API was removed
or changed; the additions are listed below.

### Added

- `osmic-style`: `Style::from_json_lenient` and `Style::from_value_lenient`
  load styles with constructs osmic can't draw (raster or extrusion layers,
  `icon-*` and other unsupported properties, unsupported sources), skip
  them and return each as a warning. `Invalid` input still fails, and
  `from_json`/`from_value` are as strict as before.
- `osmic-text`: `LabelCandidate::feature_id` and `with_feature_id`.
- `osmic-tiles`: `reader::open_file` and `FileArchiveReader` read archives
  with positioned file reads; `DEDUP_MAX_TILE_BYTES`.
- `osmic-osm`: `TagStore::with_key_limit` and `DEFAULT_KEY_LIMIT`.
- `osmic-repl`: `ReplError::RestrictedHost`, `ClientOptions::allow_local_hosts`
  and `check_public_host`.
- A release workflow that publishes to crates.io with Trusted Publishing
  (see `RELEASING.md`).

### Changed

- `osmic-viewer` and `render-static` load styles leniently and log each
  skipped construct instead of refusing the style.
- `osmic serve` reads archives with positioned file reads instead of a
  memory map. Disk reads no longer block async workers, and an archive
  truncated in place gives 500s instead of crashing the server.
- The PMTiles writer only deduplicates tiles up to 1 KiB, so its memory no
  longer grows with every distinct tile. Archives from typical inputs are
  byte-identical; identical consecutive tiles over 1 KiB are now stored
  separately.
- `osmic update` refuses a replication URL from the input file's header when
  its host is `localhost` or a loopback, private, link-local or other
  non-public address. Pass `--server` to use such a host.
- Errors from `osmic-repl` quote remote text as a short snippet with control
  characters removed.
- `osmic tiles --style` writes the style before the archive, so a failed
  style write leaves no archive.
- `osmic-app`: a plugin whose `build` fails or panics now gets `cleanup` too,
  like one whose `finish` fails. Plugins must handle cleanup after a partial
  build.
- With `SceneOptions::clip` set, a point label is placed only by the tile
  that owns the point.

### Fixed

- Labels no longer repeat when a view is composed from several tiles: a
  polygon, line-midpoint or `line-center` label is placed once per feature,
  and a point label once per point. `SkiaBackend::render_labels` no longer
  drops candidate fields.
- A GeoJSON feature with a malformed geometry is counted as invalid instead
  of failing the whole load. A bare numeric feature id takes the element
  type of its geometry (node, way or relation), so a polygon can't collide
  with a node.
- Duplicate tag keys classify by the first value, matching `Tags::get` and
  libosmium.
- `TagStore::intern_tags` stops adding keys at `DEFAULT_KEY_LIMIT` (about 8
  million), so a hostile file can't grow the interner without bound.
- `DenseNodeStore::create` refuses to overwrite a non-empty file when the
  filesystem can't lock it. The docs now say that a file-backed store dies
  with SIGBUS if the disk fills, and that it isn't sparse on Windows.

## 0.2.0 - 2026-12-14

This release rewrites most of the pipeline for correctness and scale. On the
United States extract (10.8 GB PBF) it generates z0–14 tiles in under six
minutes with 23 GB peak memory; the previous release could not finish (its
dense node store alone reserved 97 GB).

### Breaking

- The CLI installs as `osmic` (was `osmic-cli`) and refuses to overwrite
  outputs without `--force`. Usage errors exit with 2, runtime errors with 1.
- `osmic-app`: `Plugin::build`/`finish` return `Result`; `ready()` was
  removed; `App::run`/`set_runner` added. The empty `HeadlessPlugins` and
  `DefaultPlugins` groups were removed.
- `osmic-osm`: features carry typed `OsmId`s and one feature per matching
  layer; `Tags` own their values (`TagValue` is `SmolStr`) and only keys are
  interned in `TagStore`.
- `osmic-tiles`: new streaming `TileGenerator`; the external sorter returns
  `SortedRuns` read back by partition.
- `osmic-repl` was rewritten around `update_pbf`; the redb feature store and
  dirty-tile tracking were removed.
- `osmic-style`, `osmic-render`, `osmic-text`: typed style model with an
  expression evaluator; scene building, tessellation and label placement
  APIs replace the previous placeholders.
- The `mlt` feature needs Rust 1.98 (`mlt-core` 0.28).
- `osmic_core::OsmicError`/`OsmicResult` were removed; every crate has its
  own typed error (`osmic-render` gained `RenderError`).
- `osmic-accel`: the error types are only exported at the crate root (the
  `error` module is private); a machine without a Metal device reports
  `NotAvailable` instead of `MetalInit`.
- `osmic-extract`: `Entity::osm_type` is an `OsmType` (serialized as
  before), `Entity::richness` returns a `Richness`, and the public option,
  result and entity structs are `#[non_exhaustive]` (start options from
  `Default`).
- `osmic::prelude` exports the tile renderer's settings as
  `TileRenderConfig`; the raster backend's `RenderConfig` is no longer in
  the prelude (`osmic::render::RenderConfig`).
- `osmic-app`: `Phase` is `#[non_exhaustive]`; calling `App::run` or
  `App::cleanup` from a plugin hook fails the build with
  `AppError::Reentrant`.
- An interrupted CLI command exits with 128 + the signal number (130 for
  Ctrl-C, 143 for SIGTERM); `osmic serve` drains and exits 0.
- `osmic-tiles`: `DecodedFeature::tags` holds typed `AttrValue`s (numbers
  and booleans are no longer strings).
- `osmic-style`: `PropertySource::property` returns a borrowed `ValueRef`;
  `EvalError` is an enum; `text-font` is an `Arc<[String]>`.
- `osmic-style`, `osmic-render`, `osmic-text`: public enums and config
  structs are `#[non_exhaustive]`; build `SceneOptions`, `RenderConfig`,
  `TessellationOptions` and `LabelStyle` with their constructors.
  `SkiaBackend::render_labels` takes a scale and offset instead of a
  tiny-skia `Transform`.
- `osmic-core`: `Zoom` is always within 0..=22. Its field is private:
  `Zoom::new` returns an `Option`, `Zoom::clamped` saturates, `Zoom::get`
  reads the level, and `TryFrom<u8>` replaces `From<u8>`.
- `osmic-tiles`: `RenderConfig`, `TileGeneratorConfig`, `TileSummary`,
  `ArchiveOptions` (build it with `ArchiveOptions::new`), `AttributeMode`,
  `TileCompression` and `TileFormat` are `#[non_exhaustive]`. The `sorter`
  and `proto` modules and `TileFeature::encode`/`decode` are private.
- `osmic-osm`: `Role::parse` returns a `Role`, with unknown roles as
  `Role::Other`. `PbfWriterOptions`, `UnknownLayer`, `PipelineConfig`,
  `PipelineStats`, `NodeStorage`, `IncompleteWays` and `TagRetention` are
  `#[non_exhaustive]`; build `PipelineConfig` with `new()` and its setters.
- `osmic-repl`: `UpdateOptions`, `ClientOptions` and `OscLimits` are
  `#[non_exhaustive]`; build them with their setters. A non-HTTPS URL is
  `ReplError::InsecureUrl` and an unsorted or LocationsOnWays input is
  `ReplError::UnsupportedInput` (both were `ReplError::State`).
  `state::format_iso8601` returns an `Option`.
- `osmic-serve`: `ServeError::Archive` carries a typed `OpenArchiveError`.
- `osmic-tiles`: `Renderer::new` returns a `Result` and rejects an invalid
  `RenderConfig` (checked by the new `RenderConfig::validate`) instead of
  rendering nothing. `TileFeature`, `TileLayer`, `DecodedFeature`,
  `ArchiveInfo`, `LayerStats`, `AssembledTile`, `RenderedFeature` and
  `LayerTables` are `#[non_exhaustive]`; build them with their `new`
  constructors.
- `osmic-core`: `TileRange`, `ColorParseError` and `ZoomOutOfRange` are
  `#[non_exhaustive]`, and a deserialized `TileCoord` must lie on the grid
  at its zoom.
- `osmic-style`, `osmic-render`, `osmic-text`: the style model (`Style`,
  `Layer`, `VectorSource`, the `*Layer` structs), the resolved
  `FillStyle`/`LineStyle`/`CircleStyle`/`SymbolStyle`, `Interpolation`,
  `EvalContext`, `LabelCandidate` (build it with `LabelCandidate::new`),
  `PlacedLabel`, `SceneGraph` and `RenderLayer` are `#[non_exhaustive]`,
  and `PropertyValue` is sealed.
- A dense node store refuses a negative node id with
  `OsmError::NegativeNodeId`, which points to `--node-store sparse`.
- `osmic-repl`: `update_pbf` fails when the start sequence is ahead of the
  server and rejects zero limits (`ReplError::InvalidOption`). A
  replication URL with credentials is refused
  (`ReplError::UrlCredentials`).
- `--node-store file:PATH` refuses an existing file unless `--force`, and
  the store is deleted when the run ends. A path ending in `:DIGITS` needs a
  trailing `:` (`file:/a:2024:`). `--max-diffs`, `--max-diff-mb`,
  `--timeout` and `--memory-mb` reject 0.

### Added

- Sparse node index (~9 B/node, no id cap) alongside dense memory and file
  stores; `--node-store` selects one.
- libosmium-style multipolygon and boundary assembly with counted
  incomplete/invalid relations; history files are rejected.
- Tile rendering while the PBF is read, a parallel external sort with a
  memory budget (`--memory-mb`), size-budgeted tiles that drop their least
  important features, clustered and reproducible PMTiles with accurate
  metadata, and a hardened MVT decoder.
- `osmic serve`: ETags, gzip passthrough, CORS, timeouts, load shedding,
  graceful shutdown, `/healthz`/`/readyz`, TileJSON 3.0.0 and a viewer.
- `osmic update`: replication diffs applied to a PBF file with the state in
  its header (https-only by default, size limits, retries).
- `osmic extract`: CSV/JSON/GeoJSON with formula-injection protection, way
  and relation locations and Unicode-normalised deduplication.
- `TileServerPlugin` serves as the app runner; `ServerRoutes` lets other
  plugins mount routes behind the server's middleware.
- MapLibre style subset (filters and expressions), software renderer with
  dashes, halos and clipping, line-following labels, and a Mercator wgpu
  viewer with background tile loading.
- CI on Linux, macOS and Windows with MSRV, docs, cargo-deny and coverage;
  workspace lints; CONTRIBUTING and SECURITY policies.
- `osmic_tiles::reader` (feature `reader`) opens PMTiles archives after
  validating the header, with a bounded leaf-directory cache, and
  `decompress_tile` inflates tiles under a size cap. The server and the
  viewer read archives through it.
- `osmic serve` gained `--max-connections`, `--header-timeout`,
  `--drain-delay`, `--drain-timeout` and `--directory-cache`. Raster
  archives get raster tile URLs and a raster style.
- `PbfWriter` writes element metadata, LocationsOnWays and the header's
  `source`, and can copy encoded blobs verbatim.
- `Layer::from_name`, a lookup that never allocates; `load_geojson_with`
  takes a `TagRetention`.
- File-backed dense node stores are locked while open, so a second
  process gets `NodeStoreError::Locked` instead of sharing (or truncating)
  the file.
- Every library crate documents its whole public API and warns on missing
  docs.
- `osmic serve --idle-timeout` (default 60 s) closes connections with no
  request in flight, for HTTP/1 and HTTP/2, and HTTP/2 clients are pinged;
  `TileServerConfig` gained `idle_timeout` and `http2_keep_alive`.
- Styles may use legacy zoom functions (`{"base": …, "stops": …}`), which
  become `interpolate` or `step` expressions; other legacy functions are
  reported as unsupported. `sprite`, `light`, `transition` and `id` are
  accepted and ignored.
- `TileGeneratorConfig::validate`, `BBox::clamped_to_world`,
  `SceneOptions::with_zoom`, `DenseNodeStore::replace`, `ArchiveInfo::new`
  and `osmic inspect --force`.

### Changed

- Node locations are exact (1e-7°) instead of `f32`.
- Tag values are owned per feature and curated keys resolve without locks;
  each PBF block's string table is decoded once.
- Douglas–Peucker simplification is iterative on squared distances.
- The `osmic` binary uses mimalloc. PBF blocks inflate with zlib-rs.
- Dependencies updated to current releases, including wgpu 31, pmtiles
  0.28, mlt-core 0.28, geo 0.34, rstar 0.14, lru 0.19, jiff 1, cosmic-text
  0.19 and tower-http 0.7. MLT tiles use mlt-core's default encoder
  profile.
- `osmic serve` inflates gzip tiles for clients without gzip support on
  the blocking pool, a few at a time.
- The viewer evaluates the style at the camera zoom past the archive's
  deepest tiles, so line widths keep scaling and layers with a higher
  `minzoom` appear.
- `osmic extract` keeps `contact:*` tags and every other tag whose value
  no dedicated column holds; only promoted values leave the `tags` column.
- The replication client retries only transient failures (I/O, timeouts,
  5xx and 429), not TLS, DNS or redirect errors.
- `osmic update` copies the blocks no change touches verbatim, and
  re-encodes touched blocks with each object's metadata.
- Tile attributes are handled once per feature rather than once per tile
  piece (`Renderer::render` is about 3.5× faster on 200k buildings), and
  the sorter's leftover in-memory chunks are sorted in parallel.
- `osmic generate-tiles` keeps only curated tags for GeoJSON input unless
  `--all-tags` is given, as for PBF input.
- Replication timestamps are parsed and formatted with jiff. Any RFC 3339
  instant is accepted, and state files keep the canonical `Z` form.
- The replication client (ureq 3.6) uses rustls with the aws-lc-rs crypto
  provider in place of ring, which adds post-quantum key exchange.

### Fixed

- Security: rustls 0.23.48, rustls-webpki 0.103.17 and webpki-roots 1.0.12
  fix RUSTSEC-2026-0346, -0347, -0348, -0349, -0381 and -0382 in the
  replication client's TLS.
- Ways crossing tile edges keep every piece; features near an edge reach the
  neighbouring tile's buffer; MVT winding is enforced.
- Invalid UTF-8 in a PBF string table no longer drops an element's remaining
  tags.
- Outputs are written atomically, also on filesystems without no-replace
  renames (exFAT, FAT).
- Plugins added from another plugin's `build` were silently dropped.
- `scripts/publish.sh` published crates in an order that no longer matched
  their dependencies.
- Rendering: numeric and boolean style filters now match MVT attributes;
  a NaN zoom no longer panics `interpolate`; exponential interpolation no
  longer yields NaN colors; huge halos, tiny dash patterns, deep
  expressions, huge label coordinates and far-off tile zooms no longer
  hang, overflow or exhaust memory; tile seams are not double-blended and
  clipping no longer allocates a full-size mask per tile; circle strokes,
  miter limits, background layers, `text-font`, `line-center`,
  `text-rotation-alignment`, `to-number`, `coalesce` and legacy `in`
  filters behave as in MapLibre.
- osmium's missing-location marker in LocationsOnWays files is no longer
  read as a coordinate, and out-of-range node coordinates are rejected
  instead of wrapping (tile and extract pipelines).
- Invalid UTF-8 elsewhere in a block no longer drops relation tags or
  roles. A multipolygon member with a misspelled role no longer drops the
  area, and self-intersecting rings reject the relation.
- `PbfWriter` caps blocks at 16 MiB, since readers refuse larger ones. An
  empty tag key no longer shifts the tags of the nodes that follow it.
- Change files must be well-formed osmChange documents within the OSM API
  limits, and a state file for the wrong sequence is rejected.
- Malformed PMTiles headers no longer panic the server or the viewer, and
  tile inflation is capped at 64 MiB.
- The server limits connections, header reads and shutdown draining.
  Brotli or zstd archives answer 406 instead of 500, and tile
  coordinates must be canonical.
- `TileGenerator::finish` no longer hangs when it is called on a rayon
  worker or when an encoder panics. Ring areas no longer overflow on
  extreme coordinates. `TileRange::len` and `is_empty` are correct for
  inverted ranges.
- `PbfWriter` refuses a way without locations in a LocationsOnWays file,
  whose header promises them.
- A change-file size limit of `u64::MAX` no longer overflows.
- `TileCoord::children` returns `None` for an off-grid coordinate instead
  of overflowing, and `BBox::world` uses the same latitude limit as the
  Mercator projection.
- Dense node stores resolve a duplicate node id in file order (the last
  one wins, as in the sparse store) instead of by thread timing.
- A multipolygon hole whose vertices all lie on its outer ring is nested
  as a hole instead of becoming a second outer ring.
- `PbfWriter` is unusable after a write error, so a retry cannot write a
  block twice, and warns when dropped without `finish`.
- Unnamed entities are never deduplicated by `osmic extract`.
- PMTiles header bounds and centre stay ordered when all data lies beyond
  the Mercator latitude limit.
- MVT encoding drops a polygon with its holes when its exterior is too
  short, and omits layers whose features all encode to nothing.
- `Color::from_hex` accepts hex digits only.
- Line labels no longer split where a clipped polyline meets an interior
  vertex, so long roads keep their labels. Labels too large to draw no
  longer block others.
- `Camera::fit_bbox` centres on the Mercator midpoint, so tall boxes at
  high latitudes are framed evenly.
- `osmic extract --bbox` accepts a negative first longitude.
- `extract`, `generate-tiles` and `update` refuse an output that is a
  directory, the input, the `--style` file or in an unwritable directory
  before doing any work, and `generate-tiles` checks its tile settings
  before loading GeoJSON.
- A second SIGINT or SIGTERM during cleanup exits at once.
- A plugin hook that panics cleans up the app, so a later `App::build`
  fails instead of reporting a built app.

## 0.1.1 - 2026-05-07

### Added

- Added README badges for crates.io, docs.rs, license, and MSRV.
- Added a runnable `custom-plugin` example that registers a plugin and resource.
- Added regression coverage for multiple external tile sorters sharing a temp directory.

### Changed

- Bumped workspace crates, internal path dependency versions, and examples to `0.1.1`.
- Moved `NodeLocationStore` into `osmic-core` and re-exported it from the native OSM pipeline.
- Made `osmic-osm/native` opt-in at the workspace dependency level.
- Updated README quickstart and examples to match the current app lifecycle and PMTiles renderer.

### Fixed

- Fixed external sort chunk-file collisions when independent sorters use the same temp directory.
- Fixed `osmic-osm` and `osmic-tiles` `--no-default-features` builds.
- Fixed Clippy warnings across OSM assembly, extraction, and viewer input handling.
