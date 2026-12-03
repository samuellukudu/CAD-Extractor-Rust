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

Export a GeoJSON `FeatureCollection` with `cad2json --json-kind geojson`. Features include standard 2D GeoJSON geometry where practical, plus `cad_*` properties for entity handles, types, layers, styles, and exact normalized CAD geometry. Circles, arcs, and ellipses are approximated for display; hatches and unsupported entities have null geometry. The top-level `cad` foreign member embeds the complete source document and original file bytes, so `json2cad` can restore the source exactly and generate the alternate CAD format. Removing that member leaves ordinary GeoJSON for GIS tools, but it is no longer reversible to CAD.

```sh
cargo run -- cad2json "data/Floor plan.dxf" --json-kind geojson --pretty --output "output/Floor plan.geojson"
cargo run -- json2cad "output/Floor plan.geojson" --output output/restored
```

## GeoPackage spatial database

Export to a SQLite GeoPackage with one spatial feature per CAD entity. This is the default `cad2json` output format. The `cad_entities` table stores geometry plus handle, owner, type, layer, block, style, and exact CAD geometry columns. `cad_exchange` stores the complete source document and original bytes for roundtrip restoration. Export and import require the `sqlite3` command-line tool. The initial reverse path restores from `cad_exchange`; edits to `cad_entities` are queryable in GIS but do not yet modify the restored drawing.

```sh
cargo run -- cad2json "data/Floor plan.dxf" --json-kind geopackage --output "output/Floor plan.gpkg"
cargo run -- json2cad "output/Floor plan.gpkg" --output output/restored
```

`layer_semantics` provides candidate interpretations for recognized AIA-style layer prefixes and marks all other names `unmapped`. Candidate labels are hints, not authoritative project meanings. Keep the original layer names and add reviewed project-specific mappings before treating unmapped layers as semantically understood.

## Roundtrip validation

`roundtrip-check` runs CAD → JSON → CAD and compares semantic entity fingerprints, layers, blocks, types, and bounds. The current DXF writer has a known entity-loss limitation for AC1009/R12 input, which is reported as skipped. Run `cargo test` for unit and integration coverage.
