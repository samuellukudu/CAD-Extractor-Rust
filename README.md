# CAD Extractor

The Rust CLI converts DXF/DWG drawings to spatial exchange formats, restores them to DXF and DWG, and checks roundtrip fidelity. The default output is GeoPackage; use `--json-kind queryable` or `--json-kind geojson` for JSON alternatives. Run commands from `cad_extraction/`.

## Reversible, searchable JSON

Create a versioned `cad-exchange` JSON file with the original CAD document and searchable entity data:

```sh
cargo run -- cad2json "data/Floor plan.dxf" --json-kind queryable --pretty --output "output/Floor plan.cad.json"
cargo run -- json2cad "output/Floor plan.cad.json" --output output/restored
cargo run -- roundtrip-check "data/Floor plan.dxf" --output-root output/roundtrip
```

The JSON contains `document` (the complete source model), `entities` (normalized geometry and entity metadata), drawing `bounds`, and `indexes`. Indexes map handles, layers, blocks, and entity types to entity IDs; `text_exact` indexes normalized full text, `text_tokens` supports case-insensitive word and adjacent-character lookup for CJK text, and `bounds_by_entity` stores per-entity bounds. It embeds the original CAD file as base64 with an FNV-1a integrity checksum. `json2cad` restores the source-format file byte-for-byte and generates the alternate format from the parsed document. Semantic roundtrip checks require matching block counts and entity handles. The original unwrapped roundtrip JSON remains accepted; `--json-kind extracted` is not reversible.

Queryable JSON includes `spatial_audit.block_instance_bounds` for block instances. Bounds recursively apply block base points, INSERT position/scale/rotation, and MINSERT row/column offsets; each record links to the INSERT handle and block name, whose source entities are available through `indexes.by_block` and `indexes.by_handle`. `quality` distinguishes conservative geometry bounds from insert-anchor-only records where definition geometry is absent. Bounds for curved entities are conservative. The audit reports `incomplete` when definitions have no geometry, unsupported entities prevent complete coverage, or external XREF files are unavailable. XREF paths are checked relative to the drawing; external XREF geometry is not fetched or expanded.

## GeoJSON experiment

Export a CAD-oriented `FeatureCollection` with `cad2json --json-kind geojson`. Features include 2D geometry plus `cad_*` properties for entity handles, types, layers, styles, and exact normalized CAD geometry. Circles, arcs, ellipses, splines, and bulged polylines are linearized; hatch boundaries are exported as `MultiLineString`; unsupported entities have null geometry. Coordinates are local CAD X/Y values in drawing units, explicitly marked in the `cad` foreign member. They are not RFC 7946 WGS 84 longitude/latitude and require a known CRS transform before use as geographic GeoJSON. The `cad` member embeds the complete source document and original file bytes. Geometry edits to lines and polylines, layer changes to existing layers, and feature deletions are applied by `json2cad`; additions and style edits are rejected for now. Removing the `cad` member makes the file non-reversible to CAD.

```sh
cargo run -- cad2json "data/Floor plan.dxf" --json-kind geojson --pretty --output "output/Floor plan.geojson"
cargo run -- json2cad "output/Floor plan.geojson" --output output/restored
```

## GeoPackage spatial database

Export to a SQLite GeoPackage with one spatial feature per CAD entity. This is the default `cad2json` output format. `cad_entities` stores spatial features and entity attributes; `cad_layers`, `cad_blocks`, and `cad_linetypes` provide relational lookup tables; `cad_exchange` stores the complete source document and original bytes. Coordinates use the GeoPackage undefined Cartesian SRS (`-1`); drawing unit code and coordinate-space notes are stored with the exchange payload. Geometry edits to lines and polylines, layer assignments to existing layers, and entity deletions are applied by `json2cad`. New entities, style edits, edits to layer/block/linetype definitions, and geometry edits for other entity types currently return an error or are not synchronized. Export and import require the `sqlite3` command-line tool.

```sh
cargo run -- cad2json "data/Floor plan.dxf" --json-kind geopackage --output "output/Floor plan.gpkg"
cargo run -- json2cad "output/Floor plan.gpkg" --output output/restored
```

`layer_semantics` provides candidate interpretations for recognized AIA-style layer prefixes and marks all other names `unmapped`. Candidate labels are hints, not authoritative project meanings. Keep the original layer names and add reviewed project-specific mappings before treating unmapped layers as semantically understood.

## Remaining conversion priorities

The current exchange paths are useful for inspection and limited spatial edits, but they do not yet provide complete, lossless editing in the spatial formats. The main follow-up work is:

1. **Coordinate reference systems:** accept an explicit CRS or transform, record it in the exchange metadata, and reproject to WGS 84 when producing interoperable RFC 7946 GeoJSON. Without a supplied CRS, preserve CAD-local coordinates and label them as such; do not guess a geographic reference.
2. **Complete edit synchronization:** support inserting features, editing and deleting every supported CAD entity type, and updating style and layer/block/linetype definitions. Reject unsupported changes with entity-specific diagnostics so a partial restore cannot look successful.
3. **Native CAD fidelity:** define roundtrip behavior for nested block instances, dimensions, text and multiline text, hatches, proxy/custom entities, and XREF-dependent geometry. Keep native CAD properties alongside spatial approximations and report which entities cannot be represented or edited faithfully.
4. **Validation and scale:** add broader real-drawing fixtures for DWG/DXF versions and uncommon entities, verify spatial metadata and geometry validity, and benchmark export, restore, file size, and memory on both small and large drawings before changing the default format.

Until these are implemented, GeoJSON and GeoPackage should be treated as CAD-aware exchange formats with limited edits. The embedded CAD payload is required for restoration, and only the edit types listed above are synchronized today.

## Roundtrip validation

`roundtrip-check` runs CAD → JSON → CAD and compares semantic entity fingerprints, layers, blocks, types, and bounds. The current DXF writer has a known entity-loss limitation for AC1009/R12 input, which is reported as skipped. Run `cargo test` for unit and integration coverage.
