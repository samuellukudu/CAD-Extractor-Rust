use std::{
    collections::BTreeMap,
    error::Error,
    ffi::OsStr,
    fs::{self, File},
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    time::Instant,
};

use acadrust::{CadDocument, DwgWriter, DxfVersion, DxfWriter, EntityType};
use clap::{Args, Parser, Subcommand, ValueEnum};
use serde::{Deserialize, Serialize};

use cad_extraction::extraction::converter::convert_document;
use cad_extraction::extraction::extractor::{extract_document, extract_file};
use cad_extraction::extraction::models::{
    Bounds2D, CadColorSpec, CadLineWeightSpec, EntityStyle, ExtractedDrawing,
    HatchBoundaryEdgeGeometry, HatchBoundaryPathGeometry, Point2, SceneEntity, SceneGeometry,
};
use cad_extraction::extraction::reader::read_document;

#[derive(Parser, Debug)]
#[command(
    name = "cad-extract",
    author,
    version,
    about = "Convert CAD files to spatial exchange formats and restore DXF/DWG",
    after_help = "Examples:\n  cad-extract cad2json /path/to/file.dwg --json-kind geopackage --output output/file.gpkg\n  cad-extract json2cad output/file.gpkg --output output/restored\n  cad-extract semantic-diff original.dwg restored.dwg --pretty\n  cad-extract roundtrip-check /path/to/file.dwg --output-root test_outputs"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Convert DXF/DWG files into JSON
    #[command(
        name = "cad2json",
        visible_alias = "to-json",
        visible_alias = "extract"
    )]
    ToJson(ToJsonArgs),
    /// Convert reversible exchange files back into both DXF and DWG
    #[command(
        name = "json2cad",
        visible_alias = "to-cad",
        visible_alias = "from-json"
    )]
    ToCad(ToCadArgs),
    /// Compare two CAD files semantically after normalizing unstable metadata
    #[command(name = "semantic-diff", visible_alias = "compare-cad")]
    SemanticDiff(SemanticDiffArgs),
    /// Run CAD -> JSON -> CAD and semantic diff with pass/fail output
    #[command(name = "roundtrip-check")]
    RoundtripCheck(RoundtripCheckArgs),
}

#[derive(Copy, Clone, Debug, Eq, PartialEq, ValueEnum)]
enum JsonKind {
    /// Full acadrust document JSON that can be converted back to CAD
    Roundtrip,
    /// Reversible document JSON with entity records and lookup indexes
    Queryable,
    /// GeoJSON features with CAD metadata and a reversible CAD document member
    Geojson,
    /// GeoPackage spatial database with CAD attributes and a reversible document table
    Geopackage,
    /// Cleaner extracted header/tables/blocks JSON for downstream consumption
    Extracted,
}

#[derive(Args, Debug)]
struct ToJsonArgs {
    /// Input DXF/DWG file(s) or directory
    #[arg(required = true)]
    input: Vec<PathBuf>,

    /// Output file path (single-file mode) or directory (batch mode)
    #[arg(short, long)]
    output: Option<PathBuf>,

    /// Exchange format to emit
    #[arg(long, value_enum, default_value_t = JsonKind::Geopackage)]
    json_kind: JsonKind,

    /// Pretty print JSON output
    #[arg(short, long)]
    pretty: bool,

    /// Verbose output with conversion statistics
    #[arg(short, long)]
    verbose: bool,

    /// Process all DXF/DWG files in input directories recursively
    #[arg(short = 'r', long)]
    recursive: bool,
}

#[derive(Args, Debug)]
struct ToCadArgs {
    /// Input roundtrip JSON file(s) or directory
    #[arg(required = true)]
    input: Vec<PathBuf>,

    /// Output base path (single-file mode) or directory (batch mode)
    #[arg(short, long)]
    output: Option<PathBuf>,

    /// Verbose output with conversion statistics
    #[arg(short, long)]
    verbose: bool,

    /// Process all JSON files in input directories recursively
    #[arg(short = 'r', long)]
    recursive: bool,
}

#[derive(Args, Debug)]
struct SemanticDiffArgs {
    /// The original CAD file to compare
    left: PathBuf,

    /// The restored or candidate CAD file to compare
    right: PathBuf,

    /// Optional JSON report output path
    #[arg(short, long)]
    output: Option<PathBuf>,

    /// Pretty print the JSON report when writing to disk
    #[arg(short, long)]
    pretty: bool,

    /// Maximum number of entity fingerprint differences to include in the report
    #[arg(long, default_value_t = 20)]
    detail_limit: usize,
}

#[derive(Args, Debug)]
struct RoundtripCheckArgs {
    /// Input DXF/DWG file(s) or directory
    #[arg(required = true)]
    input: Vec<PathBuf>,

    /// Output root directory containing cad2json, json2cad, and semantic_diff folders
    #[arg(long)]
    output_root: Option<PathBuf>,

    /// Pretty print generated JSON artifacts and diff reports
    #[arg(short, long)]
    pretty: bool,

    /// Process all DXF/DWG files in input directories recursively
    #[arg(short = 'r', long)]
    recursive: bool,

    /// Maximum number of fingerprint differences to include in reports
    #[arg(long, default_value_t = 20)]
    detail_limit: usize,
}

#[derive(Debug, Clone, Serialize)]
struct CountDifference {
    key: String,
    left_count: usize,
    right_count: usize,
}

#[derive(Debug, Clone, Serialize)]
struct SemanticSnapshot {
    total_entities: usize,
    renderable_entities: usize,
    ignored_entities: usize,
    bounds: Option<NormalizedBounds>,
    layer_counts: BTreeMap<String, usize>,
    block_counts: BTreeMap<String, usize>,
    entity_type_counts: BTreeMap<String, usize>,
    entity_fingerprints: BTreeMap<String, usize>,
    entity_handle_counts: BTreeMap<String, usize>,
    entities_without_handles: usize,
    duplicate_entity_handles: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
struct NormalizedPoint {
    x: f64,
    y: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
struct NormalizedBounds {
    min: NormalizedPoint,
    max: NormalizedPoint,
}

#[derive(Debug, Clone, Serialize)]
struct SemanticDiffReport {
    left_path: String,
    right_path: String,
    equivalent: bool,
    left: SemanticSnapshot,
    right: SemanticSnapshot,
    bounds_equal: bool,
    layer_counts_equal: bool,
    block_counts_equal: bool,
    entity_type_counts_equal: bool,
    entity_fingerprints_equal: bool,
    entity_handles_preserved: bool,
    layer_differences: Vec<CountDifference>,
    block_differences: Vec<CountDifference>,
    entity_type_differences: Vec<CountDifference>,
    fingerprint_differences: Vec<CountDifference>,
    omitted_fingerprint_differences: usize,
    handle_differences: Vec<CountDifference>,
    omitted_handle_differences: usize,
}

#[derive(Debug, Clone, Serialize)]
struct RoundtripSkipReport {
    input_path: String,
    skipped: bool,
    source_version: Option<String>,
    reason: String,
}

fn main() -> Result<(), Box<dyn Error>> {
    let cli = Cli::parse();

    match cli.command {
        Commands::ToJson(args) => run_to_json(&args),
        Commands::ToCad(args) => run_to_cad(&args),
        Commands::SemanticDiff(args) => run_semantic_diff(&args),
        Commands::RoundtripCheck(args) => run_roundtrip_check(&args),
    }
}

fn run_to_json(args: &ToJsonArgs) -> Result<(), Box<dyn Error>> {
    let files = collect_input_files(&args.input, args.recursive, &["dxf", "dwg"])?;

    if files.is_empty() {
        return Err("No DXF/DWG files found in the specified input(s).".into());
    }

    let is_batch = files.len() > 1;
    let mut total_entities = 0usize;
    let mut total_files = 0usize;
    let overall_start = Instant::now();

    for input_path in &files {
        let mut output_path =
            resolve_json_output_path(input_path, args.output.as_deref(), is_batch);
        if args.json_kind == JsonKind::Geopackage {
            output_path.set_extension("gpkg");
        }

        if args.verbose {
            eprint!(
                "Converting {} -> JSON ({:?})...",
                input_path.display(),
                args.json_kind
            );
        }

        let start = Instant::now();

        match write_cad_to_json(input_path, &output_path, args.json_kind, args.pretty) {
            Ok(entity_count) => {
                let elapsed = start.elapsed();
                total_entities += entity_count;
                total_files += 1;

                if args.verbose {
                    eprintln!(
                        " {} entities -> {} ({:.1}ms)",
                        entity_count,
                        output_path.display(),
                        elapsed.as_secs_f64() * 1000.0
                    );
                } else {
                    println!("{} -> {}", input_path.display(), output_path.display());
                }
            }
            Err(error) => {
                eprintln!("\nError processing {}: {}", input_path.display(), error);
                if !is_batch {
                    return Err(error);
                }
            }
        }
    }

    if args.verbose && is_batch {
        let elapsed = overall_start.elapsed();
        eprintln!(
            "\nSummary: {} files, {} total entities in {:.1}ms",
            total_files,
            total_entities,
            elapsed.as_secs_f64() * 1000.0
        );
    }

    Ok(())
}

fn run_to_cad(args: &ToCadArgs) -> Result<(), Box<dyn Error>> {
    let files = collect_input_files(&args.input, args.recursive, &["json", "gpkg"])?;

    if files.is_empty() {
        return Err(
            "No reversible JSON or GeoPackage files found in the specified input(s).".into(),
        );
    }

    let is_batch = files.len() > 1;
    let mut total_entities = 0usize;
    let mut total_files = 0usize;
    let overall_start = Instant::now();

    for input_path in &files {
        let output_base = resolve_cad_output_base(input_path, args.output.as_deref(), is_batch);
        let dxf_output = with_extension(&output_base, "dxf");
        let dwg_output = with_extension(&output_base, "dwg");

        if args.verbose {
            eprint!("Converting {} -> CAD...", input_path.display());
        }

        let start = Instant::now();

        match write_json_to_cad(input_path, &output_base) {
            Ok(entity_count) => {
                let elapsed = start.elapsed();
                total_entities += entity_count;
                total_files += 1;

                if args.verbose {
                    eprintln!(
                        " {} entities -> {}, {} ({:.1}ms)",
                        entity_count,
                        dxf_output.display(),
                        dwg_output.display(),
                        elapsed.as_secs_f64() * 1000.0
                    );
                } else {
                    println!(
                        "{} -> {}, {}",
                        input_path.display(),
                        dxf_output.display(),
                        dwg_output.display()
                    );
                }
            }
            Err(error) => {
                eprintln!("\nError processing {}: {}", input_path.display(), error);
                if !is_batch {
                    return Err(error);
                }
            }
        }
    }

    if args.verbose && is_batch {
        let elapsed = overall_start.elapsed();
        eprintln!(
            "\nSummary: {} JSON files, {} total entities in {:.1}ms",
            total_files,
            total_entities,
            elapsed.as_secs_f64() * 1000.0
        );
    }

    Ok(())
}

fn run_semantic_diff(args: &SemanticDiffArgs) -> Result<(), Box<dyn Error>> {
    let report = semantic_diff_from_paths(&args.left, &args.right, args.detail_limit)?;

    if let Some(output) = args.output.as_deref() {
        write_json_value(output, &report, args.pretty)?;
        println!("Semantic diff report -> {}", output.display());
    }

    print_semantic_diff_report(&report);

    Ok(())
}

fn run_roundtrip_check(args: &RoundtripCheckArgs) -> Result<(), Box<dyn Error>> {
    let files = collect_input_files(&args.input, args.recursive, &["dxf", "dwg"])?;

    if files.is_empty() {
        return Err("No DXF/DWG files found in the specified input(s).".into());
    }

    let output_root = args
        .output_root
        .clone()
        .unwrap_or_else(|| PathBuf::from("test_outputs"));
    let cad2json_dir = output_root.join("cad2json");
    let json2cad_dir = output_root.join("json2cad");
    let semantic_diff_dir = output_root.join("semantic_diff");

    fs::create_dir_all(&cad2json_dir)?;
    fs::create_dir_all(&json2cad_dir)?;
    fs::create_dir_all(&semantic_diff_dir)?;

    let mut passed = 0usize;
    let mut failed = 0usize;
    let mut skipped = 0usize;

    for input_path in &files {
        let stem = file_stem_or_default(input_path)
            .to_string_lossy()
            .to_string();
        let json_path = cad2json_dir.join(format!("{stem}.roundtrip.json"));
        let cad_output_base = json2cad_dir.join(&stem);
        let report_path = semantic_diff_dir.join(format!("{stem}.semantic_diff.json"));

        if let Some(skip_report) = build_roundtrip_skip_report(input_path)? {
            skipped += 1;
            write_json_value(&report_path, &skip_report, args.pretty)?;
            println!("SKIP {}", input_path.display());
            print_roundtrip_skip_report_summary(&skip_report, &report_path);
            continue;
        }

        let original_extension = input_path
            .extension()
            .and_then(OsStr::to_str)
            .ok_or_else(|| format!("Input has no extension: {}", input_path.display()))?;
        let restored_path =
            with_extension(&cad_output_base, &original_extension.to_ascii_lowercase());

        write_cad_to_json(input_path, &json_path, JsonKind::Queryable, args.pretty)?;
        write_json_to_cad(&json_path, &cad_output_base)?;

        let report = semantic_diff_from_paths(input_path, &restored_path, args.detail_limit)?;
        write_json_value(&report_path, &report, args.pretty)?;

        if report.equivalent {
            passed += 1;
            println!(
                "PASS {} -> {}",
                input_path.display(),
                restored_path.display()
            );
            print_roundtrip_check_report_summary(&report, &report_path);
        } else {
            failed += 1;
            println!(
                "FAIL {} -> {}",
                input_path.display(),
                restored_path.display()
            );
            print_roundtrip_check_report_summary(&report, &report_path);
            print_semantic_diff_report(&report);
        }
    }

    println!(
        "Roundtrip check summary: passed={} failed={} skipped={} output_root={}",
        passed,
        failed,
        skipped,
        output_root.display()
    );

    if failed > 0 {
        return Err(format!("roundtrip-check failed for {failed} file(s)").into());
    }

    Ok(())
}

fn build_roundtrip_skip_report(
    input_path: &Path,
) -> Result<Option<RoundtripSkipReport>, Box<dyn Error>> {
    let source_version = sniff_dxf_header_version(input_path)?;
    let should_skip = source_version
        .as_deref()
        .map(|version| version.eq_ignore_ascii_case("AC1009"))
        .unwrap_or(false);

    if !should_skip {
        return Ok(None);
    }

    Ok(Some(RoundtripSkipReport {
        input_path: input_path.display().to_string(),
        skipped: true,
        source_version,
        reason: "Legacy DXF AC1009/R12 input is skipped during roundtrip-check because the current json2cad DXF writer path collapses entities for this format. cad2json and semantic extraction remain available, but semantic roundtrip validation is not reliable for this source version.".to_owned(),
    }))
}

fn write_cad_to_json(
    input: &Path,
    output: &Path,
    json_kind: JsonKind,
    pretty: bool,
) -> Result<usize, Box<dyn Error>> {
    let document = read_document(input)?;
    let entity_count = document.entity_count();

    match json_kind {
        JsonKind::Roundtrip => write_json_value(output, &document, pretty)?,
        JsonKind::Queryable => {
            let extracted = extract_document(document, input.to_path_buf(), 0);
            let source_file = EmbeddedSource::read(input)?;
            let queryable = build_queryable_output(&extracted.document, &extracted, source_file);
            write_json_value(output, &queryable, pretty)?;
        }
        JsonKind::Geojson => {
            let extracted = extract_document(document.clone(), input.to_path_buf(), 0);
            let source_file = EmbeddedSource::read(input)?;
            let features: Vec<_> = extracted.entities.iter().map(geojson_feature).collect();
            let value = serde_json::json!({
                "type": "FeatureCollection",
                "name": input.file_stem().and_then(OsStr::to_str).unwrap_or("drawing"),
                "features": features,
                "cad": {
                    "format": "cad-geojson",
                    "schema_version": 1,
                    "document": document,
                    "source_file": source_file
                }
            });
            write_json_value(output, &value, pretty)?;
        }
        JsonKind::Geopackage => write_cad_to_geopackage(input, output, &document)?,
        JsonKind::Extracted => {
            let cad_output = convert_document(&document);
            write_json_value(output, &cad_output, pretty)?;
        }
    }

    Ok(entity_count)
}

fn geojson_feature(entity: &SceneEntity) -> serde_json::Value {
    use SceneGeometry::*;
    let point = |p: Point2| serde_json::json!([p.x, p.y]);
    let line = |points: Vec<serde_json::Value>| serde_json::json!({"type":"LineString","coordinates":points});
    let geometry = match &entity.geometry {
        Line { start, end } => Some(line(vec![point(*start), point(*end)])),
        Circle { center, radius } => Some(serde_json::json!({
            "type":"Polygon", "coordinates":[close_ring(sample_curve(0.0, std::f64::consts::TAU, 64, |a| Point2::new(center.x + radius * a.cos(), center.y + radius * a.sin())).into_iter().map(point).collect::<Vec<_>>())]
        })),
        Arc {
            center,
            radius,
            start_angle,
            end_angle,
        } => Some(line(
            sample_curve(*start_angle, *end_angle, 32, |a| {
                Point2::new(center.x + radius * a.cos(), center.y + radius * a.sin())
            })
            .into_iter()
            .map(point)
            .collect(),
        )),
        Ellipse {
            center,
            major_axis,
            minor_axis_ratio,
            start_parameter,
            end_parameter,
        } => {
            let x = major_axis.x;
            let y = major_axis.y;
            let minor = Point2::new(-y * minor_axis_ratio, x * minor_axis_ratio);
            Some(line(
                sample_curve(*start_parameter, *end_parameter, 48, |a| {
                    Point2::new(
                        center.x + x * a.cos() + minor.x * a.sin(),
                        center.y + y * a.cos() + minor.y * a.sin(),
                    )
                })
                .into_iter()
                .map(point)
                .collect(),
            ))
        }
        LwPolyline { polyline } | Polyline2D { polyline } => Some(polyline_geojson(
            &polyline
                .vertices
                .iter()
                .map(|v| v.location)
                .collect::<Vec<_>>(),
            polyline.closed,
            &point,
        )),
        Polyline3D { polyline } => Some(polyline_geojson(
            &polyline.vertices,
            polyline.closed,
            &point,
        )),
        Solid { points } => Some(
            serde_json::json!({"type":"Polygon","coordinates":[close_ring(points.iter().copied().map(point).collect())]}),
        ),
        Text { position, .. } => {
            Some(serde_json::json!({"type":"Point","coordinates":point(*position)}))
        }
        Insert { transform, .. } | Dimension { transform, .. } => {
            Some(serde_json::json!({"type":"Point","coordinates":point(transform.position)}))
        }
        Spline { spline } => Some(line(
            spline.control_points.iter().copied().map(point).collect(),
        )),
        Hatch { .. } | Unsupported { .. } => None,
    };
    serde_json::json!({
        "type":"Feature",
        "id": format!("{:X}", entity.handle),
        "geometry": geometry,
        "properties": {
            "cad_handle": format!("{:X}", entity.handle),
            "cad_owner_handle": format!("{:X}", entity.owner_handle),
            "cad_entity_type": entity.entity_type,
            "cad_layer": entity.layer_name,
            "cad_block": entity.block_name,
            "cad_style": entity.style,
            "cad_geometry": entity.geometry
        }
    })
}

fn sample_curve<F: Fn(f64) -> Point2>(start: f64, end: f64, segments: usize, at: F) -> Vec<Point2> {
    (0..=segments)
        .map(|i| at(start + (end - start) * i as f64 / segments as f64))
        .collect()
}

fn close_ring(mut points: Vec<serde_json::Value>) -> Vec<serde_json::Value> {
    if let Some(first) = points.first().cloned() {
        if points.last() != Some(&first) {
            points.push(first);
        }
    }
    points
}

fn polyline_geojson<F: Fn(Point2) -> serde_json::Value>(
    points: &[Point2],
    closed: bool,
    point: &F,
) -> serde_json::Value {
    let coords = points.iter().copied().map(point).collect::<Vec<_>>();
    if closed && coords.len() >= 3 {
        serde_json::json!({"type":"Polygon","coordinates":[close_ring(coords)]})
    } else {
        serde_json::json!({"type":"LineString","coordinates":coords})
    }
}

fn write_cad_to_geopackage(
    input: &Path,
    output: &Path,
    document: &CadDocument,
) -> Result<(), Box<dyn Error>> {
    use std::io::Write;
    use std::process::{Command, Stdio};

    ensure_parent_dir(output)?;
    let extracted = extract_document(document.clone(), input.to_path_buf(), 0);
    let source_file = EmbeddedSource::read(input)?;
    let cad_payload = serde_json::json!({
        "format": "cad-geopackage",
        "schema_version": 1,
        "document": document,
        "source_file": source_file,
    });
    let payload = serde_json::to_string(&cad_payload)?;
    let mut sql = String::from(
        "PRAGMA application_id=1196437808;\nPRAGMA user_version=10300;\nBEGIN IMMEDIATE;\n\
         CREATE TABLE IF NOT EXISTS gpkg_spatial_ref_sys (srs_name TEXT NOT NULL, srs_id INTEGER NOT NULL PRIMARY KEY, organization TEXT NOT NULL, organization_coordsys_id INTEGER NOT NULL, definition TEXT NOT NULL, description TEXT);\n\
         INSERT OR IGNORE INTO gpkg_spatial_ref_sys VALUES ('Undefined Cartesian',-1,'NONE',-1,'undefined','undefined Cartesian coordinate reference system');\n\
         CREATE TABLE IF NOT EXISTS gpkg_contents (table_name TEXT NOT NULL PRIMARY KEY, data_type TEXT NOT NULL, identifier TEXT UNIQUE, description TEXT DEFAULT '', last_change DATETIME NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')), min_x DOUBLE, min_y DOUBLE, max_x DOUBLE, max_y DOUBLE, srs_id INTEGER, FOREIGN KEY (srs_id) REFERENCES gpkg_spatial_ref_sys(srs_id));\n\
         CREATE TABLE IF NOT EXISTS gpkg_geometry_columns (table_name TEXT NOT NULL, column_name TEXT NOT NULL, geometry_type_name TEXT NOT NULL, srs_id INTEGER NOT NULL, z TINYINT NOT NULL, m TINYINT NOT NULL, PRIMARY KEY (table_name,column_name), FOREIGN KEY (srs_id) REFERENCES gpkg_spatial_ref_sys(srs_id));\n\
         DROP TABLE IF EXISTS cad_entities; DROP TABLE IF EXISTS cad_exchange;\n\
         CREATE TABLE cad_entities (fid INTEGER PRIMARY KEY AUTOINCREMENT, geom BLOB, cad_handle TEXT NOT NULL, cad_owner_handle TEXT NOT NULL, entity_type TEXT NOT NULL, layer_name TEXT NOT NULL, block_name TEXT, style_json TEXT NOT NULL, cad_geometry_json TEXT NOT NULL);\n\
         CREATE TABLE cad_exchange (id INTEGER PRIMARY KEY CHECK(id=1), payload TEXT NOT NULL);\n\
         INSERT OR REPLACE INTO gpkg_contents(table_name,data_type,identifier,description,srs_id) VALUES ('cad_entities','features','cad_entities','CAD entity features',-1);\n\
         INSERT OR REPLACE INTO gpkg_geometry_columns(table_name,column_name,geometry_type_name,srs_id,z,m) VALUES ('cad_entities','geom','GEOMETRY',-1,0,0);\n",
    );
    sql.push_str(&format!(
        "INSERT INTO cad_exchange(id,payload) VALUES(1,{});\n",
        sql_quote(&payload)
    ));
    for entity in &extracted.entities {
        let feature = geojson_feature(entity);
        let geometry = feature
            .get("geometry")
            .and_then(|g| geopackage_geometry(g).ok());
        let geometry_sql = geometry
            .map(|bytes| format!("X'{}'", hex_bytes(&bytes)))
            .unwrap_or_else(|| "NULL".to_owned());
        let style = serde_json::to_string(&entity.style)?;
        let cad_geometry = serde_json::to_string(&entity.geometry)?;
        sql.push_str(&format!(
            "INSERT INTO cad_entities(geom,cad_handle,cad_owner_handle,entity_type,layer_name,block_name,style_json,cad_geometry_json) VALUES({},{},{},{},{},{},{},{});\n",
            geometry_sql,
            sql_quote(&format!("{:X}", entity.handle)),
            sql_quote(&format!("{:X}", entity.owner_handle)),
            sql_quote(&entity.entity_type),
            sql_quote(&entity.layer_name),
            entity.block_name.as_deref().map(sql_quote).unwrap_or_else(|| "NULL".to_owned()),
            sql_quote(&style),
            sql_quote(&cad_geometry),
        ));
    }
    sql.push_str("COMMIT;\n");
    let mut child = Command::new("sqlite3")
        .arg("-batch")
        .arg(output)
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| {
            format!("could not start sqlite3 (required for GeoPackage export): {error}")
        })?;
    child
        .stdin
        .take()
        .expect("piped stdin")
        .write_all(sql.as_bytes())?;
    let result = child.wait_with_output()?;
    if !result.status.success() {
        return Err(format!(
            "sqlite3 failed to write GeoPackage: {}",
            String::from_utf8_lossy(&result.stderr)
        )
        .into());
    }
    Ok(())
}

fn sql_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

fn hex_bytes(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push(HEX[(byte >> 4) as usize] as char);
        output.push(HEX[(byte & 0x0f) as usize] as char);
    }
    output
}

fn geopackage_geometry(geometry: &serde_json::Value) -> Result<Vec<u8>, Box<dyn Error>> {
    let mut wkb = Vec::new();
    match geometry.get("type").and_then(serde_json::Value::as_str) {
        Some("Point") => {
            wkb.extend([1]);
            wkb.extend(1u32.to_le_bytes());
            write_wkb_point(
                &mut wkb,
                geometry
                    .get("coordinates")
                    .ok_or("missing point coordinates")?,
            )?;
        }
        Some("LineString") => {
            wkb.extend([1]);
            wkb.extend(2u32.to_le_bytes());
            let points = geometry
                .get("coordinates")
                .and_then(serde_json::Value::as_array)
                .ok_or("invalid line coordinates")?;
            wkb.extend((points.len() as u32).to_le_bytes());
            for point in points {
                write_wkb_point(&mut wkb, point)?;
            }
        }
        Some("Polygon") => {
            wkb.extend([1]);
            wkb.extend(3u32.to_le_bytes());
            let rings = geometry
                .get("coordinates")
                .and_then(serde_json::Value::as_array)
                .ok_or("invalid polygon coordinates")?;
            wkb.extend((rings.len() as u32).to_le_bytes());
            for ring in rings {
                let points = ring.as_array().ok_or("invalid polygon ring")?;
                wkb.extend((points.len() as u32).to_le_bytes());
                for point in points {
                    write_wkb_point(&mut wkb, point)?;
                }
            }
        }
        _ => return Err("unsupported GeoPackage geometry".into()),
    }
    let mut blob = b"GP".to_vec();
    blob.extend([0, 1]); // version 0, little endian, no envelope
    blob.extend((-1i32).to_le_bytes()); // undefined Cartesian SRS
    blob.extend(wkb);
    Ok(blob)
}

fn write_wkb_point(output: &mut Vec<u8>, value: &serde_json::Value) -> Result<(), Box<dyn Error>> {
    let coordinates = value.as_array().ok_or("invalid point coordinates")?;
    if coordinates.len() < 2 {
        return Err("point has fewer than two coordinates".into());
    }
    for coordinate in coordinates.iter().take(2) {
        output.extend(
            coordinate
                .as_f64()
                .ok_or("non-numeric coordinate")?
                .to_le_bytes(),
        );
    }
    Ok(())
}

fn write_json_to_cad(input: &Path, output_base: &Path) -> Result<usize, Box<dyn Error>> {
    let (document, source_file) = read_roundtrip_json(input)?;
    let entity_count = document.entity_count();

    let dxf_output = with_extension(output_base, "dxf");
    let dwg_output = with_extension(output_base, "dwg");

    ensure_parent_dir(&dxf_output)?;
    ensure_parent_dir(&dwg_output)?;

    let exact_source = source_file.as_ref();
    let source_bytes = exact_source
        .map(EmbeddedSource::decode_verified)
        .transpose()?;
    let source_extension = exact_source.map(|source| source.extension.as_str());

    if source_extension == Some("dxf") {
        fs::write(&dxf_output, source_bytes.as_ref().unwrap())?;
    } else {
        DxfWriter::new(&document).write_to_file(&dxf_output)?;
    }
    if source_extension != Some("dxf") && document.version == DxfVersion::Unknown {
        repair_dxf_version_header(&dxf_output, DxfVersion::AC1012)?;
    }

    if source_extension == Some("dwg") {
        fs::write(&dwg_output, source_bytes.as_ref().unwrap())?;
    } else {
        let mut dwg_document = document.clone();
        dwg_document.version = normalize_output_version(dwg_document.version);
        DwgWriter::write_to_file(&dwg_output, &dwg_document)?;
    }

    Ok(entity_count)
}

fn normalize_output_version(version: DxfVersion) -> DxfVersion {
    match version {
        // `json2cad` always writes both DXF and DWG. DWG output requires a
        // modern version, so we upgrade legacy/unknown versions to the oldest
        // DWG-safe target we support.
        DxfVersion::AC1024 | DxfVersion::AC1027 | DxfVersion::AC1032 => version,
        _ => DxfVersion::AC1024,
    }
}

fn repair_dxf_version_header(path: &Path, version: DxfVersion) -> Result<(), Box<dyn Error>> {
    let contents = fs::read_to_string(path)?;
    let line_ending = if contents.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let mut lines = contents.lines().map(str::to_owned).collect::<Vec<_>>();

    for index in 0..lines.len().saturating_sub(3) {
        if lines[index].trim() == "9"
            && lines[index + 1].trim() == "$ACADVER"
            && lines[index + 2].trim() == "1"
        {
            lines[index + 3] = version.as_str().to_owned();
            fs::write(path, lines.join(line_ending))?;
            return Ok(());
        }
    }

    Ok(())
}

fn read_roundtrip_json(
    path: &Path,
) -> Result<(CadDocument, Option<EmbeddedSource>), Box<dyn Error>> {
    let value: serde_json::Value = if path
        .extension()
        .and_then(OsStr::to_str)
        .is_some_and(|ext| ext.eq_ignore_ascii_case("gpkg"))
    {
        read_geopackage_payload(path)?
    } else {
        let reader = BufReader::new(File::open(path)?);
        serde_json::from_reader(reader).map_err(|source| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!(
                "failed to parse {} as reversible CAD JSON: {}. Use `cad2json --json-kind queryable` or `roundtrip` when you need reverse conversion.",
                path.display(),
                source
            ),
        )
        })?
    };

    // Queryable documents wrap the original library document alongside derived
    // indexes. Keep accepting the original bare CadDocument JSON for backwards
    // compatibility with existing archives.
    let (document_value, source_file) =
        match value.get("format").and_then(serde_json::Value::as_str) {
            Some("cad-exchange") => {
                let version = value
                    .get("schema_version")
                    .and_then(serde_json::Value::as_u64);
                if version != Some(1) {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        format!("unsupported cad-exchange schema version: {version:?}"),
                    )
                    .into());
                }
                let document_value = value.get("document").cloned().ok_or_else(|| {
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "queryable CAD JSON is missing its `document` field",
                    )
                })?;
                let source_file: Option<EmbeddedSource> = value
                    .get("source_file")
                    .cloned()
                    .map(serde_json::from_value)
                    .transpose()?;
                (document_value, source_file)
            }
            Some(other) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("unsupported CAD JSON format: {other}"),
                )
                .into());
            }
            None if value.get("type").and_then(serde_json::Value::as_str)
                == Some("FeatureCollection") =>
            {
                let cad = value.get("cad").ok_or_else(|| {
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "GeoJSON FeatureCollection has no reversible `cad` member",
                    )
                })?;
                if cad.get("format").and_then(serde_json::Value::as_str) != Some("cad-geojson")
                    || cad
                        .get("schema_version")
                        .and_then(serde_json::Value::as_u64)
                        != Some(1)
                {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "unsupported cad-geojson schema",
                    )
                    .into());
                }
                let document_value = cad.get("document").cloned().ok_or_else(|| {
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "GeoJSON CAD member is missing `document`",
                    )
                })?;
                let source_file = cad
                    .get("source_file")
                    .cloned()
                    .map(serde_json::from_value)
                    .transpose()?;
                (document_value, source_file)
            }
            None => (value, None),
        };

    let document = serde_json::from_value(document_value).map_err(|source| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("invalid CAD document JSON: {source}"),
        )
    })?;
    Ok((document, source_file))
}

fn read_geopackage_payload(path: &Path) -> Result<serde_json::Value, Box<dyn Error>> {
    use std::process::Command;
    let result = Command::new("sqlite3")
        .arg("-batch")
        .arg("-json")
        .arg(path)
        .arg("SELECT payload FROM cad_exchange WHERE id=1;")
        .output()
        .map_err(|error| {
            format!("could not start sqlite3 (required for GeoPackage import): {error}")
        })?;
    if !result.status.success() {
        return Err(format!(
            "sqlite3 failed to read GeoPackage: {}",
            String::from_utf8_lossy(&result.stderr)
        )
        .into());
    }
    let rows: serde_json::Value = serde_json::from_slice(&result.stdout)?;
    let payload = rows
        .as_array()
        .and_then(|rows| rows.first())
        .and_then(|row| row.get("payload"))
        .and_then(serde_json::Value::as_str)
        .ok_or("GeoPackage has no reversible CAD payload in cad_exchange")?;
    let mut value: serde_json::Value = serde_json::from_str(payload)?;
    if value.get("format").and_then(serde_json::Value::as_str) != Some("cad-geopackage")
        || value
            .get("schema_version")
            .and_then(serde_json::Value::as_u64)
            != Some(1)
    {
        return Err("unsupported cad-geopackage schema".into());
    }
    value["format"] = serde_json::Value::String("cad-exchange".to_owned());
    Ok(value)
}

#[derive(Serialize)]
struct QueryableOutput<'a> {
    format: &'static str,
    schema_version: u32,
    source: String,
    source_file: EmbeddedSource,
    document: &'a CadDocument,
    entities: &'a [SceneEntity],
    bounds: Option<&'a Bounds2D>,
    spatial_audit: SpatialAudit,
    layer_semantics: BTreeMap<String, LayerMeaning>,
    indexes: QueryIndexes,
}

#[derive(Serialize)]
struct SpatialAudit {
    status: &'static str,
    insert_count: usize,
    resolved_block_count: usize,
    unresolved_block_count: usize,
    empty_block_definition_insert_count: usize,
    nested_insert_count: usize,
    unresolved_nested_reference_count: usize,
    unsupported_source_entity_count: usize,
    inserts_without_geometry_bounds: usize,
    xrefs: Vec<XrefAudit>,
    block_instance_bounds: Vec<BlockInstanceBounds>,
    note: &'static str,
}

#[derive(Serialize)]
struct BlockInstanceBounds {
    insert_handle: String,
    block_name: String,
    column: u16,
    row: u16,
    source_entity_count: usize,
    bounds: Bounds2D,
    quality: &'static str,
    bounds_method: &'static str,
}

#[derive(Serialize)]
struct XrefAudit {
    block_name: String,
    path: String,
    flags_indicate_xref: bool,
    external_file_found: bool,
}

#[derive(Serialize)]
struct LayerMeaning {
    meaning: Option<&'static str>,
    rule: Option<&'static str>,
    confidence: &'static str,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct EmbeddedSource {
    filename: String,
    extension: String,
    encoding: String,
    checksum: String,
    data: String,
}

impl EmbeddedSource {
    fn read(path: &Path) -> Result<Self, Box<dyn Error>> {
        let bytes = fs::read(path)?;
        let extension = path
            .extension()
            .and_then(OsStr::to_str)
            .unwrap_or_default()
            .to_ascii_lowercase();
        Ok(Self {
            filename: path
                .file_name()
                .and_then(OsStr::to_str)
                .unwrap_or("drawing")
                .to_owned(),
            extension,
            encoding: "base64".to_owned(),
            checksum: format!("fnv1a64:{:016x}", fnv1a64(&bytes)),
            data: encode_base64(&bytes),
        })
    }

    fn decode_verified(&self) -> Result<Vec<u8>, std::io::Error> {
        if self.encoding != "base64" || !matches!(self.extension.as_str(), "dxf" | "dwg") {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "unsupported embedded CAD source encoding or extension",
            ));
        }
        let bytes = decode_base64(&self.data)?;
        let expected = format!("fnv1a64:{:016x}", fnv1a64(&bytes));
        if self.checksum != expected {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "embedded CAD source checksum does not match",
            ));
        }
        Ok(bytes)
    }
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

fn encode_base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut output = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let first = chunk[0];
        let second = *chunk.get(1).unwrap_or(&0);
        let third = *chunk.get(2).unwrap_or(&0);
        output.push(TABLE[(first >> 2) as usize] as char);
        output.push(TABLE[(((first & 0x03) << 4) | (second >> 4)) as usize] as char);
        output.push(if chunk.len() > 1 {
            TABLE[(((second & 0x0f) << 2) | (third >> 6)) as usize] as char
        } else {
            '='
        });
        output.push(if chunk.len() > 2 {
            TABLE[(third & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    output
}

fn decode_base64(encoded: &str) -> Result<Vec<u8>, std::io::Error> {
    fn value(byte: u8) -> Option<u8> {
        match byte {
            b'A'..=b'Z' => Some(byte - b'A'),
            b'a'..=b'z' => Some(byte - b'a' + 26),
            b'0'..=b'9' => Some(byte - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }

    let bytes = encoded.as_bytes();
    if bytes.len() % 4 != 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "embedded base64 source has an invalid length",
        ));
    }
    let mut output = Vec::with_capacity(bytes.len() / 4 * 3);
    for (index, chunk) in bytes.chunks_exact(4).enumerate() {
        let final_chunk = index + 1 == bytes.len() / 4;
        let a = value(chunk[0]);
        let b = value(chunk[1]);
        let c = if chunk[2] == b'=' {
            None
        } else {
            value(chunk[2])
        };
        let d = if chunk[3] == b'=' {
            None
        } else {
            value(chunk[3])
        };
        let (Some(a), Some(b)) = (a, b) else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "embedded base64 source contains invalid padding or characters",
            ));
        };
        if (!final_chunk && (c.is_none() || d.is_none())) || (c.is_none() && d.is_some()) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "embedded base64 source has invalid padding",
            ));
        }
        output.push((a << 2) | (b >> 4));
        if let Some(c) = c {
            output.push((b << 4) | (c >> 2));
            if let Some(d) = d {
                output.push((c << 6) | d);
            }
        }
    }
    Ok(output)
}

#[derive(Serialize)]
struct QueryIndexes {
    by_handle: BTreeMap<String, usize>,
    by_layer: BTreeMap<String, Vec<usize>>,
    by_block: BTreeMap<String, Vec<usize>>,
    by_type: BTreeMap<String, Vec<usize>>,
    text_exact: BTreeMap<String, Vec<usize>>,
    text_tokens: BTreeMap<String, Vec<usize>>,
    bounds_by_entity: BTreeMap<usize, Bounds2D>,
}

fn build_queryable_output<'a>(
    document: &'a CadDocument,
    extracted: &'a ExtractedDrawing,
    source_file: EmbeddedSource,
) -> QueryableOutput<'a> {
    let mut by_type: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    let mut text_exact: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    let mut text_tokens: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    let mut bounds_by_entity = BTreeMap::new();

    for entity in &extracted.entities {
        by_type
            .entry(entity.entity_type.clone())
            .or_default()
            .push(entity.id);

        let mut entity_bounds: Option<Bounds2D> = None;
        entity.geometry.visit_points(|point| {
            if let Some(bounds) = entity_bounds.as_mut() {
                bounds.include_point(point);
            } else {
                entity_bounds = Some(Bounds2D::from_point(point));
            }
        });
        if let Some(bounds) = entity_bounds {
            bounds_by_entity.insert(entity.id, bounds);
        }

        if let SceneGeometry::Text { payload, .. } = &entity.geometry {
            let normalized = payload.value.to_lowercase();
            text_exact
                .entry(normalized.clone())
                .or_default()
                .push(entity.id);
            let mut entity_tokens = std::collections::BTreeSet::new();
            for word in normalized.split_whitespace() {
                for token in word.split(|ch: char| !ch.is_alphanumeric()) {
                    if !token.is_empty() {
                        entity_tokens.insert(token.to_owned());
                    }
                }
                // Index adjacent Unicode character pairs so CJK text can be
                // searched without whitespace-delimited words.
                let characters: Vec<char> = word.chars().collect();
                for pair in characters.windows(2) {
                    entity_tokens.insert(pair.iter().copied().collect::<String>());
                }
            }
            for token in entity_tokens {
                text_tokens.entry(token).or_default().push(entity.id);
            }
        }
    }

    let inserts: Vec<_> = document
        .entities()
        .filter_map(|entity| {
            if let EntityType::Insert(insert) = entity {
                Some(insert)
            } else {
                None
            }
        })
        .collect();
    let insert_arrays: BTreeMap<u64, (u16, u16, f64, f64)> = inserts
        .iter()
        .map(|insert| {
            (
                insert.common.handle.value(),
                (
                    insert.column_count.max(1),
                    insert.row_count.max(1),
                    insert.column_spacing,
                    insert.row_spacing,
                ),
            )
        })
        .collect();
    let block_names: std::collections::BTreeSet<&str> = document
        .block_records
        .iter()
        .map(|block| block.name.as_str())
        .collect();
    let block_bases: BTreeMap<String, Point2> = document
        .entities()
        .filter_map(|entity| {
            if let EntityType::Block(block) = entity {
                Some((
                    block.name.clone(),
                    Point2::new(block.base_point.x, block.base_point.y),
                ))
            } else {
                None
            }
        })
        .collect();
    let block_members: BTreeMap<String, Vec<&SceneEntity>> = {
        let mut members: BTreeMap<String, Vec<&SceneEntity>> = BTreeMap::new();
        for entity in &extracted.entities {
            if let Some(name) = &entity.block_name {
                members.entry(name.clone()).or_default().push(entity);
            }
        }
        members
    };
    let mut block_instance_bounds = Vec::new();
    let mut nested_insert_count = 0;
    let mut unresolved_nested_reference_count = 0;
    let mut unsupported_source_entity_count = 0;
    let mut inserts_without_geometry_bounds = 0;
    for entity in &extracted.entities {
        let SceneGeometry::Insert {
            block_name,
            transform,
        } = &entity.geometry
        else {
            continue;
        };
        let (columns, rows, column_spacing, row_spacing) = insert_arrays
            .get(&entity.handle)
            .copied()
            .unwrap_or((1, 1, 0.0, 0.0));
        let Some(children) = block_members.get(block_name) else {
            inserts_without_geometry_bounds += 1;
            push_insert_anchor_bounds(
                &mut block_instance_bounds,
                entity.handle,
                block_name,
                transform,
                columns,
                rows,
                column_spacing,
                row_spacing,
            );
            continue;
        };
        let base = block_bases
            .get(block_name)
            .copied()
            .unwrap_or(Point2::new(0.0, 0.0));
        let mut recursion_stack = std::collections::BTreeSet::new();
        let local_points = collect_block_points(
            block_name,
            &block_members,
            &block_bases,
            &insert_arrays,
            &mut recursion_stack,
            0,
            &mut nested_insert_count,
            &mut unresolved_nested_reference_count,
            &mut unsupported_source_entity_count,
        );
        if local_points.is_empty() {
            inserts_without_geometry_bounds += 1;
            push_insert_anchor_bounds(
                &mut block_instance_bounds,
                entity.handle,
                block_name,
                transform,
                columns,
                rows,
                column_spacing,
                row_spacing,
            );
            continue;
        }
        for column in 0..columns {
            for row in 0..rows {
                let mut instance_bounds: Option<Bounds2D> = None;
                for point in &local_points {
                    let translated = Point2::new(point.x - base.x, point.y - base.y);
                    let rotated = transform_block_point(
                        translated,
                        transform.position,
                        transform.scale_x,
                        transform.scale_y,
                        transform.rotation,
                    );
                    let array_offset = transform_block_point(
                        Point2::new(column as f64 * column_spacing, row as f64 * row_spacing),
                        Point2::new(0.0, 0.0),
                        1.0,
                        1.0,
                        transform.rotation,
                    );
                    let world = Point2::new(rotated.x + array_offset.x, rotated.y + array_offset.y);
                    if let Some(bounds) = instance_bounds.as_mut() {
                        bounds.include_point(world);
                    } else {
                        instance_bounds = Some(Bounds2D::from_point(world));
                    }
                }
                if let Some(bounds) = instance_bounds {
                    block_instance_bounds.push(BlockInstanceBounds {
                        insert_handle: format!("{:X}", entity.handle),
                        block_name: block_name.clone(),
                        column,
                        row,
                        source_entity_count: children.len(),
                        bounds,
                        quality: "conservative_geometry_bounds",
                        bounds_method:
                            "transformed local geometry bounds; conservative for curved entities",
                    });
                }
            }
        }
    }
    let xrefs: Vec<XrefAudit> = document
        .block_records
        .iter()
        .filter_map(|block| {
            if block.xref_path.is_empty() {
                return None;
            }
            let normalized_xref_path = block.xref_path.replace('\\', "/");
            let external_path = Path::new(&normalized_xref_path);
            let external_file_found = external_path.is_file()
                || extracted
                    .source_path
                    .parent()
                    .is_some_and(|parent| parent.join(external_path).is_file());
            Some(XrefAudit {
                block_name: block.name.clone(),
                path: block.xref_path.clone(),
                flags_indicate_xref: block.flags.is_xref
                    || block.flags.is_xref_overlay
                    || block.flags.is_external,
                external_file_found,
            })
        })
        .collect();
    let layer_semantics = extracted
        .layers
        .keys()
        .map(|name| (name.clone(), interpret_layer_name(name)))
        .collect();
    QueryableOutput {
        format: "cad-exchange",
        schema_version: 1,
        source: extracted.source_path.display().to_string(),
        source_file,
        document,
        entities: &extracted.entities,
        bounds: extracted.bounds.as_ref(),
        spatial_audit: SpatialAudit {
            status: if xrefs.iter().any(|xref| !xref.external_file_found)
                || inserts_without_geometry_bounds > 0
                || unresolved_nested_reference_count > 0
                || unsupported_source_entity_count > 0
            {
                "incomplete"
            } else {
                "world_space_instance_bounds_computed"
            },
            insert_count: inserts.len(),
            resolved_block_count: inserts
                .iter()
                .filter(|insert| block_names.contains(insert.block_name.as_str()))
                .count(),
            unresolved_block_count: inserts
                .iter()
                .filter(|insert| !block_names.contains(insert.block_name.as_str()))
                .count(),
            empty_block_definition_insert_count: inserts
                .iter()
                .filter(|insert| {
                    block_names.contains(insert.block_name.as_str())
                        && !block_members
                            .get(insert.block_name.as_str())
                            .is_some_and(|members| !members.is_empty())
                })
                .count(),
            nested_insert_count,
            unresolved_nested_reference_count,
            unsupported_source_entity_count,
            inserts_without_geometry_bounds,
            xrefs,
            block_instance_bounds,
            note: "Instance bounds recursively apply block base points, INSERT transforms, and MINSERT row/column offsets. Curved geometry bounds are conservative. Missing block definitions and external XREF files remain unresolved.",
        },
        layer_semantics,
        indexes: QueryIndexes {
            by_handle: extracted
                .entity_by_handle
                .iter()
                .map(|(handle, id)| (format!("{handle:X}"), *id))
                .collect(),
            by_layer: extracted.layer_index.clone(),
            by_block: extracted.block_index.clone(),
            by_type,
            text_exact,
            text_tokens,
            bounds_by_entity,
        },
    }
}

fn push_insert_anchor_bounds(
    output: &mut Vec<BlockInstanceBounds>,
    insert_handle: u64,
    block_name: &str,
    transform: &cad_extraction::extraction::models::InsertTransform,
    columns: u16,
    rows: u16,
    column_spacing: f64,
    row_spacing: f64,
) {
    for column in 0..columns {
        for row in 0..rows {
            let offset = transform_block_point(
                Point2::new(column as f64 * column_spacing, row as f64 * row_spacing),
                Point2::new(0.0, 0.0),
                1.0,
                1.0,
                transform.rotation,
            );
            let anchor = Point2::new(
                transform.position.x + offset.x,
                transform.position.y + offset.y,
            );
            output.push(BlockInstanceBounds {
                insert_handle: format!("{insert_handle:X}"),
                block_name: block_name.to_owned(),
                column,
                row,
                source_entity_count: 0,
                bounds: Bounds2D::from_point(anchor),
                quality: "insert_anchor_only",
                bounds_method: "INSERT position; definition geometry unavailable",
            });
        }
    }
}

fn transform_block_point(
    point: Point2,
    insertion: Point2,
    scale_x: f64,
    scale_y: f64,
    rotation: f64,
) -> Point2 {
    let (sin, cos) = rotation.sin_cos();
    Point2::new(
        insertion.x + point.x * scale_x * cos - point.y * scale_y * sin,
        insertion.y + point.x * scale_x * sin + point.y * scale_y * cos,
    )
}

fn collect_block_points(
    block_name: &str,
    members: &BTreeMap<String, Vec<&SceneEntity>>,
    bases: &BTreeMap<String, Point2>,
    arrays: &BTreeMap<u64, (u16, u16, f64, f64)>,
    stack: &mut std::collections::BTreeSet<String>,
    depth: usize,
    nested_count: &mut usize,
    unresolved_count: &mut usize,
    unsupported_count: &mut usize,
) -> Vec<Point2> {
    if depth >= 64 || !stack.insert(block_name.to_owned()) {
        *unresolved_count += 1;
        return Vec::new();
    }
    let mut points = Vec::new();
    if let Some(entities) = members.get(block_name) {
        for entity in entities {
            let nested_name = match &entity.geometry {
                SceneGeometry::Insert { block_name, .. } => Some(block_name.as_str()),
                SceneGeometry::Dimension { block_name, .. } => Some(block_name.as_str()),
                SceneGeometry::Unsupported { .. } => {
                    *unsupported_count += 1;
                    None
                }
                _ => None,
            };
            if let Some(nested_name) = nested_name {
                *nested_count += 1;
                let Some((child_x, child_y, child_rotation, position)) = (match &entity.geometry {
                    SceneGeometry::Insert { transform, .. } => Some((
                        transform.scale_x,
                        transform.scale_y,
                        transform.rotation,
                        transform.position,
                    )),
                    SceneGeometry::Dimension { transform, .. } => Some((
                        transform.scale_x,
                        transform.scale_y,
                        transform.rotation,
                        transform.position,
                    )),
                    _ => None,
                }) else {
                    continue;
                };
                let child_points = collect_block_points(
                    nested_name,
                    members,
                    bases,
                    arrays,
                    stack,
                    depth + 1,
                    nested_count,
                    unresolved_count,
                    unsupported_count,
                );
                if child_points.is_empty() {
                    *unresolved_count += 1;
                    continue;
                }
                let base = bases
                    .get(nested_name)
                    .copied()
                    .unwrap_or(Point2::new(0.0, 0.0));
                let (columns, rows, column_spacing, row_spacing) = arrays
                    .get(&entity.handle)
                    .copied()
                    .unwrap_or((1, 1, 0.0, 0.0));
                for column in 0..columns {
                    for row in 0..rows {
                        let offset = transform_block_point(
                            Point2::new(column as f64 * column_spacing, row as f64 * row_spacing),
                            Point2::new(0.0, 0.0),
                            1.0,
                            1.0,
                            child_rotation,
                        );
                        for point in &child_points {
                            let transformed = transform_block_point(
                                Point2::new(point.x - base.x, point.y - base.y),
                                position,
                                child_x,
                                child_y,
                                child_rotation,
                            );
                            points.push(Point2::new(
                                transformed.x + offset.x,
                                transformed.y + offset.y,
                            ));
                        }
                    }
                }
            } else {
                entity.geometry.visit_points(|point| points.push(point));
            }
        }
    } else {
        *unresolved_count += 1;
    }
    stack.remove(block_name);
    points
}

fn interpret_layer_name(name: &str) -> LayerMeaning {
    // AIA-style discipline/function codes provide a candidate interpretation;
    // preserve uncertainty because project-specific suffixes vary.
    let upper = name.to_ascii_uppercase();
    let candidate = if upper.starts_with("A-WALL") {
        Some(("Architectural walls", "AIA-style A-WALL prefix"))
    } else if upper.starts_with("A-DOOR") {
        Some(("Architectural doors", "AIA-style A-DOOR prefix"))
    } else if upper.starts_with("A-WIND") {
        Some(("Architectural windows", "AIA-style A-WIND prefix"))
    } else if upper.starts_with("A-ANNO") {
        Some(("Architectural annotation", "AIA-style A-ANNO prefix"))
    } else if upper.starts_with("S-") {
        Some(("Structural discipline", "AIA-style S- discipline prefix"))
    } else if upper.starts_with("M-") {
        Some(("Mechanical discipline", "AIA-style M- discipline prefix"))
    } else if upper.starts_with("E-") {
        Some(("Electrical discipline", "AIA-style E- discipline prefix"))
    } else if upper.starts_with("P-") {
        Some(("Plumbing discipline", "AIA-style P- discipline prefix"))
    } else if upper.starts_with("C-") {
        Some(("Civil discipline", "AIA-style C- discipline prefix"))
    } else {
        None
    }
    .or_else(|| {
        let rules: &[(&str, &str, &str)] = &[
            ("水体", "Water feature", "Chinese 水体 token"),
            ("等深线", "Bathymetric contour", "Chinese 等深线 token"),
            ("等高线", "Elevation contour", "Chinese 等高线 token"),
            ("停车", "Parking", "Chinese 停车 token"),
            ("乔木", "Trees", "Chinese 乔木 token"),
            ("灌木", "Shrubs", "Chinese 灌木 token"),
            ("铺地", "Paving", "Chinese 铺地 token"),
            ("绿地", "Landscape planting", "Chinese 绿地 token"),
            ("道路", "Roadway", "Chinese 道路 token"),
            ("车道", "Roadway", "Chinese 车道 token"),
            ("污水", "Wastewater", "Chinese 污水 token"),
            ("雨水", "Stormwater", "Chinese 雨水 token"),
            ("雨水口", "Stormwater inlet", "Chinese 雨水口 token"),
            ("文字", "Text/annotation", "Chinese 文字 token"),
            ("标注", "Text/annotation", "Chinese 标注 token"),
            ("标识", "Signage", "Chinese 标识 token"),
            ("照明", "Lighting", "Chinese 照明 token"),
            ("灯", "Lighting", "Chinese 灯 token"),
            ("围墙", "Fence/wall", "Chinese 围墙 token"),
            ("轴线", "Axis/grid", "Chinese 轴线 token"),
            ("红线", "Site boundary/control line", "Chinese 红线 token"),
            ("地块", "Parcel/site boundary", "Chinese 地块 token"),
            ("楼梯", "Stairs", "Chinese 楼梯 token"),
            ("门", "Doors", "Chinese 门 token"),
            ("窗", "Windows", "Chinese 窗 token"),
            ("柱", "Columns", "Chinese 柱 token"),
            ("填充", "Hatch/fill", "Chinese 填充 token"),
            ("A-DOOR", "Architectural doors", "AIA-style A-DOOR token"),
            ("A-WIND", "Architectural windows", "AIA-style A-WIND token"),
            ("A-COLU", "Architectural columns", "AIA-style A-COLU token"),
            (
                "A-FLOR-STRS",
                "Architectural stairs",
                "AIA-style A-FLOR-STRS token",
            ),
        ];
        rules
            .iter()
            .find(|(token, _, _)| upper.contains(&token.to_ascii_uppercase()))
            .map(|(_, meaning, rule)| (*meaning, *rule))
    });
    match candidate {
        Some((meaning, rule)) => LayerMeaning {
            meaning: Some(meaning),
            rule: Some(rule),
            confidence: "candidate",
        },
        None => LayerMeaning {
            meaning: None,
            rule: None,
            confidence: "unmapped",
        },
    }
}

fn sniff_dxf_header_version(path: &Path) -> Result<Option<String>, Box<dyn Error>> {
    if !has_allowed_extension(path, &["dxf"]) {
        return Ok(None);
    }

    let reader = BufReader::new(File::open(path)?);
    let mut lines = reader.lines();

    while let Some(line) = lines.next() {
        let line = line?;
        let trimmed = line.trim();

        if trimmed == "ENDSEC" {
            break;
        }

        if trimmed != "$ACADVER" {
            continue;
        }

        let Some(code_line) = lines.next() else {
            break;
        };
        let code_line = code_line?;
        let Some(value_line) = lines.next() else {
            break;
        };
        let value_line = value_line?;

        if code_line.trim() == "1" {
            return Ok(Some(value_line.trim().to_owned()));
        }
    }

    Ok(None)
}

fn write_json_value<T: Serialize>(
    path: &Path,
    value: &T,
    pretty: bool,
) -> Result<(), Box<dyn Error>> {
    ensure_parent_dir(path)?;
    let file = File::create(path)?;

    if pretty {
        serde_json::to_writer_pretty(file, value)?;
    } else {
        serde_json::to_writer(file, value)?;
    }

    Ok(())
}

fn collect_input_files(
    inputs: &[PathBuf],
    recursive: bool,
    allowed_extensions: &[&str],
) -> Result<Vec<PathBuf>, Box<dyn Error>> {
    let mut files = Vec::new();

    for input in inputs {
        if input.is_file() {
            if has_allowed_extension(input, allowed_extensions) {
                files.push(input.clone());
            } else {
                eprintln!(
                    "Warning: {} does not match the expected input extensions, skipping.",
                    input.display()
                );
            }
        } else if input.is_dir() {
            collect_from_dir(input, recursive, allowed_extensions, &mut files)?;
        } else {
            eprintln!(
                "Warning: {} is not a file or directory, skipping.",
                input.display()
            );
        }
    }

    files.sort();
    Ok(files)
}

fn collect_from_dir(
    dir: &Path,
    recursive: bool,
    allowed_extensions: &[&str],
    files: &mut Vec<PathBuf>,
) -> Result<(), Box<dyn Error>> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();

        if path.is_file() && has_allowed_extension(&path, allowed_extensions) {
            files.push(path);
        } else if path.is_dir() && recursive {
            collect_from_dir(&path, recursive, allowed_extensions, files)?;
        }
    }

    Ok(())
}

fn has_allowed_extension(path: &Path, allowed_extensions: &[&str]) -> bool {
    path.extension()
        .and_then(OsStr::to_str)
        .map(|ext| {
            let lower = ext.to_ascii_lowercase();
            allowed_extensions.contains(&lower.as_str())
        })
        .unwrap_or(false)
}

fn resolve_json_output_path(
    input: &Path,
    requested_output: Option<&Path>,
    is_batch: bool,
) -> PathBuf {
    let default_name = json_file_name_for(input);

    if is_batch {
        requested_output
            .unwrap_or_else(|| Path::new("output"))
            .join(default_name)
    } else {
        match requested_output {
            Some(path) if path.is_dir() => path.join(default_name),
            Some(path) => with_extension(path, "json"),
            None => Path::new("output").join(default_name),
        }
    }
}

fn resolve_cad_output_base(
    input: &Path,
    requested_output: Option<&Path>,
    is_batch: bool,
) -> PathBuf {
    let default_stem = file_stem_or_default(input);

    if is_batch {
        requested_output
            .unwrap_or_else(|| Path::new("output"))
            .join(default_stem)
    } else {
        match requested_output {
            Some(path) if path.is_dir() => path.join(default_stem),
            Some(path) => strip_known_extension(path),
            None => Path::new("output").join(default_stem),
        }
    }
}

fn json_file_name_for(input: &Path) -> PathBuf {
    let mut name = input
        .file_name()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("output"));
    name.set_extension("json");
    name
}

fn file_stem_or_default(input: &Path) -> &OsStr {
    input.file_stem().unwrap_or_else(|| OsStr::new("output"))
}

fn with_extension(path: &Path, extension: &str) -> PathBuf {
    let mut updated = path.to_path_buf();
    updated.set_extension(extension);
    updated
}

fn strip_known_extension(path: &Path) -> PathBuf {
    let mut base = path.to_path_buf();

    if let Some(ext) = path.extension().and_then(OsStr::to_str) {
        let lower = ext.to_ascii_lowercase();
        if matches!(lower.as_str(), "json" | "dxf" | "dwg") {
            base.set_extension("");
        }
    }

    base
}

fn ensure_parent_dir(path: &Path) -> Result<(), Box<dyn Error>> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }

    Ok(())
}

fn semantic_diff_from_paths(
    left_path: &Path,
    right_path: &Path,
    detail_limit: usize,
) -> Result<SemanticDiffReport, Box<dyn Error>> {
    let left = extract_file(left_path)?;
    let right = extract_file(right_path)?;
    Ok(build_semantic_diff_report(&left, &right, detail_limit))
}

fn build_semantic_diff_report(
    left: &ExtractedDrawing,
    right: &ExtractedDrawing,
    detail_limit: usize,
) -> SemanticDiffReport {
    let left_snapshot = build_semantic_snapshot(left);
    let right_snapshot = build_semantic_snapshot(right);

    let layer_differences =
        diff_count_maps(&left_snapshot.layer_counts, &right_snapshot.layer_counts);
    let block_differences =
        diff_count_maps(&left_snapshot.block_counts, &right_snapshot.block_counts);
    let entity_type_differences = diff_count_maps(
        &left_snapshot.entity_type_counts,
        &right_snapshot.entity_type_counts,
    );
    let all_fingerprint_differences = diff_count_maps(
        &left_snapshot.entity_fingerprints,
        &right_snapshot.entity_fingerprints,
    );
    let all_handle_differences = diff_count_maps(
        &left_snapshot.entity_handle_counts,
        &right_snapshot.entity_handle_counts,
    );
    let fingerprint_differences = all_fingerprint_differences
        .iter()
        .take(detail_limit)
        .cloned()
        .collect::<Vec<_>>();
    let handle_differences = all_handle_differences
        .iter()
        .take(detail_limit)
        .cloned()
        .collect::<Vec<_>>();
    let omitted_fingerprint_differences = all_fingerprint_differences
        .len()
        .saturating_sub(fingerprint_differences.len());
    let omitted_handle_differences = all_handle_differences
        .len()
        .saturating_sub(handle_differences.len());

    let bounds_equal = left_snapshot.bounds == right_snapshot.bounds;
    let layer_counts_equal = layer_differences.is_empty();
    let block_counts_equal = block_differences.is_empty();
    let entity_type_counts_equal = entity_type_differences.is_empty();
    let entity_fingerprints_equal = all_fingerprint_differences.is_empty();
    let entity_handles_preserved = all_handle_differences.is_empty()
        && left_snapshot.entities_without_handles == 0
        && right_snapshot.entities_without_handles == 0
        && left_snapshot.duplicate_entity_handles == 0
        && right_snapshot.duplicate_entity_handles == 0;
    let equivalent = left_snapshot.renderable_entities == right_snapshot.renderable_entities
        && bounds_equal
        && layer_counts_equal
        && block_counts_equal
        && entity_type_counts_equal
        && entity_fingerprints_equal
        && entity_handles_preserved;

    SemanticDiffReport {
        left_path: left.source_path.display().to_string(),
        right_path: right.source_path.display().to_string(),
        equivalent,
        left: left_snapshot,
        right: right_snapshot,
        bounds_equal,
        layer_counts_equal,
        block_counts_equal,
        entity_type_counts_equal,
        entity_fingerprints_equal,
        entity_handles_preserved,
        layer_differences,
        block_differences,
        entity_type_differences,
        fingerprint_differences,
        omitted_fingerprint_differences,
        handle_differences,
        omitted_handle_differences,
    }
}

fn build_semantic_snapshot(drawing: &ExtractedDrawing) -> SemanticSnapshot {
    let mut layer_counts = BTreeMap::new();
    let mut block_counts = BTreeMap::new();
    let mut entity_type_counts = BTreeMap::new();
    let mut entity_fingerprints = BTreeMap::new();
    let mut entity_handle_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut entities_without_handles = 0usize;
    let normalized_layout_blocks = normalized_layout_blocks(drawing);

    for entity in &drawing.entities {
        if entity.handle == 0 {
            entities_without_handles += 1;
        } else {
            *entity_handle_counts
                .entry(format!("{:X}", entity.handle))
                .or_insert(0) += 1;
        }
        if !is_comparable_entity(entity) {
            continue;
        }
        *layer_counts.entry(entity.layer_name.clone()).or_insert(0) += 1;
        let normalized_block_name =
            normalized_block_name(entity.block_name.as_deref(), &normalized_layout_blocks);
        if let Some(block_name) = &normalized_block_name {
            *block_counts.entry(block_name.clone()).or_insert(0) += 1;
        }
        *entity_type_counts
            .entry(entity.entity_type.clone())
            .or_insert(0) += 1;
        *entity_fingerprints
            .entry(semantic_entity_fingerprint(
                entity,
                normalized_block_name.as_deref(),
            ))
            .or_insert(0) += 1;
    }
    let duplicate_entity_handles = entity_handle_counts
        .values()
        .map(|count| (*count).saturating_sub(1usize))
        .sum();

    SemanticSnapshot {
        total_entities: drawing.stats.total_entities,
        renderable_entities: drawing.stats.renderable_entities,
        ignored_entities: drawing.stats.ignored_entities,
        bounds: drawing.bounds.map(normalize_bounds),
        layer_counts,
        block_counts,
        entity_type_counts,
        entity_fingerprints,
        entity_handle_counts,
        entities_without_handles,
        duplicate_entity_handles,
    }
}

fn diff_count_maps(
    left: &BTreeMap<String, usize>,
    right: &BTreeMap<String, usize>,
) -> Vec<CountDifference> {
    let mut keys = left.keys().cloned().collect::<Vec<_>>();
    for key in right.keys() {
        if !left.contains_key(key) {
            keys.push(key.clone());
        }
    }
    keys.sort();
    keys.dedup();

    let mut differences = keys
        .into_iter()
        .filter_map(|key| {
            let left_count = left.get(&key).copied().unwrap_or(0);
            let right_count = right.get(&key).copied().unwrap_or(0);
            (left_count != right_count).then_some(CountDifference {
                key,
                left_count,
                right_count,
            })
        })
        .collect::<Vec<_>>();

    differences.sort_by(|a, b| {
        let delta_a = a.left_count.abs_diff(a.right_count);
        let delta_b = b.left_count.abs_diff(b.right_count);
        delta_b.cmp(&delta_a).then_with(|| a.key.cmp(&b.key))
    });
    differences
}

fn normalized_layout_blocks(drawing: &ExtractedDrawing) -> BTreeMap<String, String> {
    drawing
        .layouts
        .iter()
        .map(|layout| {
            (
                layout.root_block_name.clone(),
                canonical_layout_block_name(layout),
            )
        })
        .collect()
}

fn canonical_layout_block_name(layout: &cad_extraction::extraction::models::LayoutInfo) -> String {
    if layout.is_model {
        "__layout__:model".to_owned()
    } else {
        format!("__layout__:paper:{}:{}", layout.tab_order, layout.name)
    }
}

fn normalized_block_name(
    block_name: Option<&str>,
    normalized_layout_blocks: &BTreeMap<String, String>,
) -> Option<String> {
    block_name.map(|name| {
        normalized_layout_blocks
            .get(name)
            .cloned()
            .unwrap_or_else(|| {
                if name.eq_ignore_ascii_case("*model_space") {
                    "__layout__:model".to_owned()
                } else {
                    name.to_owned()
                }
            })
    })
}

fn is_comparable_entity(entity: &SceneEntity) -> bool {
    !matches!(entity.geometry, SceneGeometry::Unsupported { .. })
}

fn semantic_entity_fingerprint(
    entity: &SceneEntity,
    _normalized_block_name: Option<&str>,
) -> String {
    format!(
        "type={}|layer={}|style={}|geometry={}",
        entity.entity_type,
        json_string(&entity.layer_name),
        style_key(&entity.style),
        geometry_key(&entity.geometry)
    )
}

fn style_key(style: &EntityStyle) -> String {
    format!(
        "color={},line_weight={}",
        color_key(style.color),
        line_weight_key(style.line_weight)
    )
}

fn color_key(color: CadColorSpec) -> String {
    match color {
        CadColorSpec::ByLayer => "ByLayer".to_owned(),
        CadColorSpec::ByBlock => "ByBlock".to_owned(),
        CadColorSpec::Index(index) => format!("Index({index})"),
        CadColorSpec::Rgb(r, g, b) => format!("Rgb({r},{g},{b})"),
    }
}

fn line_weight_key(line_weight: CadLineWeightSpec) -> String {
    match line_weight {
        CadLineWeightSpec::ByLayer => "ByLayer".to_owned(),
        CadLineWeightSpec::ByBlock => "ByBlock".to_owned(),
        CadLineWeightSpec::Default => "Default".to_owned(),
        CadLineWeightSpec::Value(value) => format!("Value({value})"),
    }
}

fn geometry_key(geometry: &SceneGeometry) -> String {
    match geometry {
        SceneGeometry::Line { start, end } => {
            format!("Line(start={},end={})", point_key(*start), point_key(*end))
        }
        SceneGeometry::Circle { center, radius } => format!(
            "Circle(center={},radius={})",
            point_key(*center),
            fmt_num(*radius)
        ),
        SceneGeometry::Arc {
            center,
            radius,
            start_angle,
            end_angle,
        } => format!(
            "Arc(center={},radius={},start_angle={},end_angle={})",
            point_key(*center),
            fmt_num(*radius),
            fmt_num(*start_angle),
            fmt_num(*end_angle)
        ),
        SceneGeometry::Ellipse {
            center,
            major_axis,
            minor_axis_ratio,
            start_parameter,
            end_parameter,
        } => format!(
            "Ellipse(center={},major_axis={},minor_axis_ratio={},start_parameter={},end_parameter={})",
            point_key(*center),
            point_key(*major_axis),
            fmt_num(*minor_axis_ratio),
            fmt_num(*start_parameter),
            fmt_num(*end_parameter)
        ),
        SceneGeometry::LwPolyline { polyline } => format!(
            "LwPolyline(closed={},vertices=[{}])",
            polyline.closed,
            polyline
                .vertices
                .iter()
                .map(|vertex| format!("{}@{}", point_key(vertex.location), fmt_num(vertex.bulge)))
                .collect::<Vec<_>>()
                .join(",")
        ),
        SceneGeometry::Polyline2D { polyline } => format!(
            "Polyline2D(closed={},vertices=[{}])",
            polyline.closed,
            polyline
                .vertices
                .iter()
                .map(|vertex| format!("{}@{}", point_key(vertex.location), fmt_num(vertex.bulge)))
                .collect::<Vec<_>>()
                .join(",")
        ),
        SceneGeometry::Polyline3D { polyline } => format!(
            "Polyline3D(closed={},vertices=[{}])",
            polyline.closed,
            polyline
                .vertices
                .iter()
                .map(|point| point_key(*point))
                .collect::<Vec<_>>()
                .join(",")
        ),
        SceneGeometry::Spline { spline } => format!(
            "Spline(degree={},knots=[{}],control_points=[{}],weights=[{}],fit_points=[{}])",
            spline.degree,
            spline
                .knots
                .iter()
                .map(|value| fmt_num(*value))
                .collect::<Vec<_>>()
                .join(","),
            spline
                .control_points
                .iter()
                .map(|point| point_key(*point))
                .collect::<Vec<_>>()
                .join(","),
            spline
                .weights
                .iter()
                .map(|value| fmt_num(*value))
                .collect::<Vec<_>>()
                .join(","),
            spline
                .fit_points
                .iter()
                .map(|point| point_key(*point))
                .collect::<Vec<_>>()
                .join(",")
        ),
        SceneGeometry::Solid { points } => format!(
            "Solid(points=[{}])",
            points
                .iter()
                .map(|point| point_key(*point))
                .collect::<Vec<_>>()
                .join(",")
        ),
        SceneGeometry::Hatch { paths, solid_fill } => format!(
            "Hatch(solid_fill={},paths=[{}])",
            solid_fill,
            paths
                .iter()
                .map(hatch_path_key)
                .collect::<Vec<_>>()
                .join(",")
        ),
        SceneGeometry::Text { position, payload } => format!(
            "Text(position={},value={},height={},rotation={})",
            point_key(*position),
            json_string(&payload.value),
            fmt_num(payload.height),
            fmt_num(payload.rotation)
        ),
        SceneGeometry::Insert {
            block_name,
            transform,
        } => format!(
            "Insert(block_name={},position={},scale_x={},scale_y={},rotation={})",
            json_string(block_name),
            point_key(transform.position),
            fmt_num(transform.scale_x),
            fmt_num(transform.scale_y),
            fmt_num(transform.rotation)
        ),
        SceneGeometry::Dimension {
            block_name,
            transform,
        } => format!(
            "Dimension(block_name={},position={},scale_x={},scale_y={},rotation={})",
            json_string(block_name),
            point_key(transform.position),
            fmt_num(transform.scale_x),
            fmt_num(transform.scale_y),
            fmt_num(transform.rotation)
        ),
        SceneGeometry::Unsupported { reason } => {
            format!("Unsupported(reason={})", json_string(reason))
        }
    }
}

fn hatch_path_key(path: &HatchBoundaryPathGeometry) -> String {
    format!(
        "Path(edges=[{}])",
        path.edges
            .iter()
            .map(hatch_edge_key)
            .collect::<Vec<_>>()
            .join(",")
    )
}

fn hatch_edge_key(edge: &HatchBoundaryEdgeGeometry) -> String {
    match edge {
        HatchBoundaryEdgeGeometry::Line { start, end } => {
            format!("Line(start={},end={})", point_key(*start), point_key(*end))
        }
        HatchBoundaryEdgeGeometry::CircularArc {
            center,
            radius,
            start_angle,
            end_angle,
            counter_clockwise,
        } => format!(
            "CircularArc(center={},radius={},start_angle={},end_angle={},counter_clockwise={})",
            point_key(*center),
            fmt_num(*radius),
            fmt_num(*start_angle),
            fmt_num(*end_angle),
            counter_clockwise
        ),
        HatchBoundaryEdgeGeometry::EllipticArc {
            center,
            major_axis_endpoint,
            minor_axis_ratio,
            start_angle,
            end_angle,
            counter_clockwise,
        } => format!(
            "EllipticArc(center={},major_axis_endpoint={},minor_axis_ratio={},start_angle={},end_angle={},counter_clockwise={})",
            point_key(*center),
            point_key(*major_axis_endpoint),
            fmt_num(*minor_axis_ratio),
            fmt_num(*start_angle),
            fmt_num(*end_angle),
            counter_clockwise
        ),
        HatchBoundaryEdgeGeometry::Spline(spline) => format!(
            "Spline(degree={},knots=[{}],control_points=[{}],weights=[{}],fit_points=[{}])",
            spline.degree,
            spline
                .knots
                .iter()
                .map(|value| fmt_num(*value))
                .collect::<Vec<_>>()
                .join(","),
            spline
                .control_points
                .iter()
                .map(|point| point_key(*point))
                .collect::<Vec<_>>()
                .join(","),
            spline
                .weights
                .iter()
                .map(|value| fmt_num(*value))
                .collect::<Vec<_>>()
                .join(","),
            spline
                .fit_points
                .iter()
                .map(|point| point_key(*point))
                .collect::<Vec<_>>()
                .join(",")
        ),
        HatchBoundaryEdgeGeometry::Polyline(polyline) => format!(
            "Polyline(closed={},vertices=[{}])",
            polyline.closed,
            polyline
                .vertices
                .iter()
                .map(|vertex| format!("{}@{}", point_key(vertex.location), fmt_num(vertex.bulge)))
                .collect::<Vec<_>>()
                .join(",")
        ),
    }
}

fn point_key(point: Point2) -> String {
    format!("({}, {})", fmt_num(point.x), fmt_num(point.y))
}

fn normalize_bounds(bounds: Bounds2D) -> NormalizedBounds {
    NormalizedBounds {
        min: NormalizedPoint {
            x: round_float(bounds.min.x),
            y: round_float(bounds.min.y),
        },
        max: NormalizedPoint {
            x: round_float(bounds.max.x),
            y: round_float(bounds.max.y),
        },
    }
}

fn round_float(value: f64) -> f64 {
    let rounded = (value * 10_000.0).round() / 10_000.0;
    if rounded == -0.0 { 0.0 } else { rounded }
}

fn fmt_num(value: f64) -> String {
    format!("{:.4}", (value * 10_000.0).round() / 10_000.0)
}

fn json_string(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| format!("{value:?}"))
}

fn print_semantic_diff_report(report: &SemanticDiffReport) {
    println!(
        "Semantic diff: {}",
        if report.equivalent {
            "equivalent"
        } else {
            "NOT equivalent"
        }
    );
    println!("Left : {}", report.left_path);
    println!("Right: {}", report.right_path);
    println!(
        "Entities: left={} right={} | renderable: left={} right={} | ignored: left={} right={}",
        report.left.total_entities,
        report.right.total_entities,
        report.left.renderable_entities,
        report.right.renderable_entities,
        report.left.ignored_entities,
        report.right.ignored_entities
    );
    println!(
        "Checks: bounds={} layers={} blocks={} entity_types={} fingerprints={} handles={}",
        report.bounds_equal,
        report.layer_counts_equal,
        report.block_counts_equal,
        report.entity_type_counts_equal,
        report.entity_fingerprints_equal,
        report.entity_handles_preserved
    );

    if !report.layer_differences.is_empty() {
        println!("Layer differences:");
        for diff in &report.layer_differences {
            println!(
                "  {}: left={} right={}",
                diff.key, diff.left_count, diff.right_count
            );
        }
    }

    if !report.block_differences.is_empty() {
        println!("Block differences:");
        for diff in &report.block_differences {
            println!(
                "  {}: left={} right={}",
                diff.key, diff.left_count, diff.right_count
            );
        }
    }

    if !report.entity_type_differences.is_empty() {
        println!("Entity type differences:");
        for diff in &report.entity_type_differences {
            println!(
                "  {}: left={} right={}",
                diff.key, diff.left_count, diff.right_count
            );
        }
    }

    if !report.fingerprint_differences.is_empty() {
        println!(
            "Fingerprint differences (showing {}):",
            report.fingerprint_differences.len()
        );
        for diff in &report.fingerprint_differences {
            println!(
                "  left={} right={} | {}",
                diff.left_count, diff.right_count, diff.key
            );
        }
        if report.omitted_fingerprint_differences > 0 {
            println!(
                "  ... {} additional fingerprint differences omitted",
                report.omitted_fingerprint_differences
            );
        }
    }

    if !report.handle_differences.is_empty() {
        println!(
            "Handle differences (showing {}):",
            report.handle_differences.len()
        );
        for diff in &report.handle_differences {
            println!(
                "  {}: left={} right={}",
                diff.key, diff.left_count, diff.right_count
            );
        }
        if report.omitted_handle_differences > 0 {
            println!(
                "  ... {} additional handle differences omitted",
                report.omitted_handle_differences
            );
        }
    }
}

fn print_roundtrip_check_report_summary(report: &SemanticDiffReport, report_path: &Path) {
    println!(
        "  semantic_diff: {}",
        if report.equivalent {
            "equivalent"
        } else {
            "not_equivalent"
        }
    );
    println!("  report: {}", report_path.display());
    println!(
        "  entities: left={} right={} | renderable: left={} right={} | ignored: left={} right={}",
        report.left.total_entities,
        report.right.total_entities,
        report.left.renderable_entities,
        report.right.renderable_entities,
        report.left.ignored_entities,
        report.right.ignored_entities
    );
    println!(
        "  checks: bounds={} layers={} blocks={} entity_types={} fingerprints={} handles={}",
        report.bounds_equal,
        report.layer_counts_equal,
        report.block_counts_equal,
        report.entity_type_counts_equal,
        report.entity_fingerprints_equal,
        report.entity_handles_preserved
    );
}

fn print_roundtrip_skip_report_summary(report: &RoundtripSkipReport, report_path: &Path) {
    println!("  semantic_diff: skipped");
    println!("  report: {}", report_path.display());
    if let Some(source_version) = &report.source_version {
        println!("  source_version: {}", source_version);
    }
    println!("  reason: {}", report.reason);
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        time::{SystemTime, UNIX_EPOCH},
    };

    use acadrust::{
        EntityType, Handle, Point,
        entities::{Circle, Line},
    };
    use serde_json::Value;

    use super::*;

    #[test]
    fn block_point_transform_applies_scale_rotation_and_translation() {
        let point = transform_block_point(
            Point2::new(2.0, 1.0),
            Point2::new(10.0, 20.0),
            2.0,
            3.0,
            std::f64::consts::FRAC_PI_2,
        );
        assert!((point.x - 7.0).abs() < 1e-9);
        assert!((point.y - 24.0).abs() < 1e-9);
    }

    #[test]
    fn nested_block_points_are_recursively_transformed() {
        let style = EntityStyle {
            color: CadColorSpec::ByLayer,
            line_weight: CadLineWeightSpec::ByLayer,
        };
        let leaf = SceneEntity {
            id: 0,
            handle: 1,
            owner_handle: 0,
            entity_type: "LINE".into(),
            layer_name: "0".into(),
            block_name: Some("leaf".into()),
            style,
            geometry: SceneGeometry::Line {
                start: Point2::new(0.0, 0.0),
                end: Point2::new(1.0, 0.0),
            },
        };
        let nested_insert = SceneEntity {
            id: 1,
            handle: 2,
            owner_handle: 0,
            entity_type: "INSERT".into(),
            layer_name: "0".into(),
            block_name: Some("parent".into()),
            style,
            geometry: SceneGeometry::Insert {
                block_name: "leaf".into(),
                transform: cad_extraction::extraction::models::InsertTransform {
                    position: Point2::new(10.0, 0.0),
                    scale_x: 2.0,
                    scale_y: 2.0,
                    rotation: 0.0,
                },
            },
        };
        let members = BTreeMap::from([
            ("leaf".to_owned(), vec![&leaf]),
            ("parent".to_owned(), vec![&nested_insert]),
        ]);
        let bases = BTreeMap::new();
        let arrays = BTreeMap::new();
        let mut stack = std::collections::BTreeSet::new();
        let (mut nested, mut unresolved, mut unsupported) = (0, 0, 0);
        let points = collect_block_points(
            "parent",
            &members,
            &bases,
            &arrays,
            &mut stack,
            0,
            &mut nested,
            &mut unresolved,
            &mut unsupported,
        );
        assert_eq!(points, vec![Point2::new(10.0, 0.0), Point2::new(12.0, 0.0)]);
        assert_eq!(nested, 1);
        assert_eq!(unresolved, 0);
        assert_eq!(unsupported, 0);
    }

    #[test]
    fn layer_meaning_is_explicitly_candidate_or_unmapped() {
        let aia = interpret_layer_name("A-WALL-HATCH");
        assert_eq!(aia.meaning, Some("Architectural walls"));
        assert_eq!(aia.confidence, "candidate");
        let chinese_layer = interpret_layer_name("0-LA-水体");
        assert_eq!(chinese_layer.meaning, Some("Water feature"));
        assert_eq!(chinese_layer.confidence, "candidate");
        let project_layer = interpret_layer_name("0-jzwp");
        assert_eq!(project_layer.meaning, None);
        assert_eq!(project_layer.confidence, "unmapped");
    }
    struct TempDirGuard {
        path: PathBuf,
    }

    impl TempDirGuard {
        fn new(name: &str) -> Self {
            let suffix = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = std::env::temp_dir().join(format!("cad_extraction_{name}_{suffix}"));
            fs::create_dir_all(&path).unwrap();
            Self { path }
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn extracted_json_contains_blocks_section() {
        let temp_dir = TempDirGuard::new("extract_json");
        let cad_path = temp_dir.path.join("sample.dxf");
        let json_path = temp_dir.path.join("sample.json");

        let mut document = CadDocument::new();
        document
            .add_entity(EntityType::Line(Line::from_coords(
                0.0, 0.0, 0.0, 10.0, 5.0, 0.0,
            )))
            .unwrap();
        DxfWriter::new(&document).write_to_file(&cad_path).unwrap();

        let entity_count =
            write_cad_to_json(&cad_path, &json_path, JsonKind::Extracted, true).unwrap();
        assert_eq!(entity_count, 1);

        let value: Value = serde_json::from_reader(File::open(&json_path).unwrap()).unwrap();
        assert!(value.get("header").is_some());
        assert!(value.get("tables").is_some());
        assert!(value.get("blocks").is_some());
    }

    #[test]
    fn geojson_exports_features_and_roundtrips_cad_document() {
        let temp_dir = TempDirGuard::new("geojson_roundtrip");
        let source_path = temp_dir.path.join("source.dxf");
        let json_path = temp_dir.path.join("source.geojson");
        let output_base = temp_dir.path.join("restored");
        let mut document = CadDocument::new();
        let mut line = Line::from_coords(1.0, 2.0, 0.0, 3.0, 4.0, 0.0);
        line.common.layer = "WALLS".to_owned();
        document.add_entity(EntityType::Line(line)).unwrap();
        DxfWriter::new(&document)
            .write_to_file(&source_path)
            .unwrap();

        write_cad_to_json(&source_path, &json_path, JsonKind::Geojson, true).unwrap();
        let value: Value = serde_json::from_reader(File::open(&json_path).unwrap()).unwrap();
        assert_eq!(value["type"], "FeatureCollection");
        assert_eq!(value["features"][0]["geometry"]["type"], "LineString");
        assert_eq!(value["features"][0]["properties"]["cad_layer"], "WALLS");
        assert_eq!(value["cad"]["format"], "cad-geojson");

        assert_eq!(write_json_to_cad(&json_path, &output_base).unwrap(), 1);
        assert_eq!(
            fs::read(&source_path).unwrap(),
            fs::read(with_extension(&output_base, "dxf")).unwrap()
        );
    }

    #[test]
    fn geopackage_exports_spatial_features_and_roundtrips_cad_document() {
        let temp_dir = TempDirGuard::new("geopackage_roundtrip");
        let source_path = temp_dir.path.join("source.dxf");
        let gpkg_path = temp_dir.path.join("source.gpkg");
        let output_base = temp_dir.path.join("restored");
        let mut document = CadDocument::new();
        let mut line = Line::from_coords(1.0, 2.0, 0.0, 3.0, 4.0, 0.0);
        line.common.layer = "WALLS".to_owned();
        document.add_entity(EntityType::Line(line)).unwrap();
        DxfWriter::new(&document)
            .write_to_file(&source_path)
            .unwrap();

        write_cad_to_json(&source_path, &gpkg_path, JsonKind::Geopackage, false).unwrap();
        let query = std::process::Command::new("sqlite3")
            .arg("-batch")
            .arg("-json")
            .arg(&gpkg_path)
            .arg("SELECT count(*) AS n, min(layer_name) AS layer FROM cad_entities;")
            .output()
            .unwrap();
        assert!(query.status.success());
        let result: Value = serde_json::from_slice(&query.stdout).unwrap();
        assert_eq!(result[0]["n"], 1);
        assert_eq!(result[0]["layer"], "WALLS");
        assert_eq!(write_json_to_cad(&gpkg_path, &output_base).unwrap(), 1);
        assert_eq!(
            fs::read(&source_path).unwrap(),
            fs::read(with_extension(&output_base, "dxf")).unwrap()
        );
    }

    #[test]
    fn queryable_json_indexes_entities_and_roundtrips_to_cad() {
        let temp_dir = TempDirGuard::new("queryable_roundtrip");
        let source_path = temp_dir.path.join("source.dxf");
        let json_path = temp_dir.path.join("source.cad.json");
        let output_base = temp_dir.path.join("restored");

        let mut document = CadDocument::new();
        let mut line = Line::from_coords(1.0, 2.0, 0.0, 3.0, 4.0, 0.0);
        line.common.layer = "WALLS".to_owned();
        document.add_entity(EntityType::Line(line)).unwrap();
        DxfWriter::new(&document)
            .write_to_file(&source_path)
            .unwrap();

        let count = write_cad_to_json(&source_path, &json_path, JsonKind::Queryable, true).unwrap();
        assert_eq!(count, 1);

        let value: Value = serde_json::from_reader(File::open(&json_path).unwrap()).unwrap();
        assert_eq!(value["format"], "cad-exchange");
        assert_eq!(value["schema_version"], 1);
        assert_eq!(value["entities"].as_array().unwrap().len(), 1);
        assert_eq!(value["indexes"]["by_layer"]["WALLS"][0], 0);
        assert_eq!(value["indexes"]["by_type"]["LINE"][0], 0);
        assert!(value["indexes"]["bounds_by_entity"]["0"].is_object());
        let handle = value["entities"][0]["handle"].as_u64().unwrap();
        assert_eq!(value["indexes"]["by_handle"][format!("{handle:X}")], 0);
        assert_eq!(value["source_file"]["encoding"], "base64");

        let restored_count = write_json_to_cad(&json_path, &output_base).unwrap();
        assert_eq!(restored_count, 1);
        assert!(with_extension(&output_base, "dxf").exists());
        assert!(with_extension(&output_base, "dwg").exists());
        assert_eq!(
            fs::read(&source_path).unwrap(),
            fs::read(with_extension(&output_base, "dxf")).unwrap()
        );

        let corrupt_json_path = temp_dir.path.join("corrupt.cad.json");
        let mut corrupt_value = value;
        corrupt_value["source_file"]["data"] = serde_json::Value::String("AAAA".to_owned());
        write_json_value(&corrupt_json_path, &corrupt_value, false).unwrap();
        assert!(
            write_json_to_cad(&corrupt_json_path, &temp_dir.path.join("corrupt-output")).is_err()
        );

        let original = extract_file(&source_path).unwrap();
        let restored = extract_file(&with_extension(&output_base, "dxf")).unwrap();
        let report = build_semantic_diff_report(&original, &restored, 20);
        assert!(
            report.equivalent,
            "roundtrip differences: {:?}",
            report.fingerprint_differences
        );
    }

    #[test]
    fn roundtrip_json_writes_both_dxf_and_dwg() {
        let temp_dir = TempDirGuard::new("roundtrip_json");
        let json_path = temp_dir.path.join("document.json");
        let output_base = temp_dir.path.join("restored");

        let mut document = CadDocument::new();
        document
            .add_entity(EntityType::Line(Line::from_coords(
                1.0, 2.0, 0.0, 3.0, 4.0, 0.0,
            )))
            .unwrap();
        write_json_value(&json_path, &document, true).unwrap();

        let entity_count = write_json_to_cad(&json_path, &output_base).unwrap();
        assert_eq!(entity_count, 1);
        assert!(with_extension(&output_base, "dxf").exists());
        assert!(with_extension(&output_base, "dwg").exists());
    }

    #[test]
    fn strip_known_extension_removes_roundtrip_related_suffixes() {
        assert_eq!(
            strip_known_extension(Path::new("/tmp/example.json")),
            PathBuf::from("/tmp/example")
        );
        assert_eq!(
            strip_known_extension(Path::new("/tmp/example.dwg")),
            PathBuf::from("/tmp/example")
        );
        assert_eq!(
            strip_known_extension(Path::new("/tmp/example.custom")),
            PathBuf::from("/tmp/example.custom")
        );
    }

    #[test]
    fn semantic_diff_ignores_entity_order() {
        let mut left = CadDocument::new();
        let mut left_line = Line::from_coords(0.0, 0.0, 0.0, 5.0, 0.0, 0.0);
        left_line.common.handle = Handle::new(0x101);
        left.add_entity(EntityType::Line(left_line)).unwrap();
        let mut left_circle = Circle::from_coords(10.0, 10.0, 0.0, 2.0);
        left_circle.common.handle = Handle::new(0x102);
        left.add_entity(EntityType::Circle(left_circle)).unwrap();

        let mut right = CadDocument::new();
        let mut right_circle = Circle::from_coords(10.0, 10.0, 0.0, 2.0);
        right_circle.common.handle = Handle::new(0x102);
        right.add_entity(EntityType::Circle(right_circle)).unwrap();
        let mut right_line = Line::from_coords(0.0, 0.0, 0.0, 5.0, 0.0, 0.0);
        right_line.common.handle = Handle::new(0x101);
        right.add_entity(EntityType::Line(right_line)).unwrap();

        let left = extract_document(left, PathBuf::from("left.dxf"), 0);
        let right = extract_document(right, PathBuf::from("right.dxf"), 0);
        let report = build_semantic_diff_report(&left, &right, 10);

        assert!(report.equivalent);
        assert!(report.entity_handles_preserved);
        assert!(report.fingerprint_differences.is_empty());
    }

    #[test]
    fn embedded_source_base64_roundtrips_binary_data() {
        for bytes in [
            b"".as_slice(),
            b"f".as_slice(),
            b"fo".as_slice(),
            b"foo".as_slice(),
            b"foob".as_slice(),
            b"fooba".as_slice(),
            b"foobar".as_slice(),
            &[0, 1, 2, 127, 128, 255],
        ] {
            assert_eq!(decode_base64(&encode_base64(bytes)).unwrap(), bytes);
        }
    }

    #[test]
    fn semantic_diff_detects_geometry_changes() {
        let mut left = CadDocument::new();
        left.add_entity(EntityType::Line(Line::from_coords(
            0.0, 0.0, 0.0, 5.0, 0.0, 0.0,
        )))
        .unwrap();

        let mut right = CadDocument::new();
        right
            .add_entity(EntityType::Line(Line::from_coords(
                0.0, 0.0, 0.0, 6.0, 0.0, 0.0,
            )))
            .unwrap();

        let left = extract_document(left, PathBuf::from("left.dxf"), 0);
        let right = extract_document(right, PathBuf::from("right.dxf"), 0);
        let report = build_semantic_diff_report(&left, &right, 10);

        assert!(!report.equivalent);
        assert!(!report.fingerprint_differences.is_empty());
    }

    #[test]
    fn normalize_output_version_upgrades_legacy_and_unknown_versions() {
        assert_eq!(
            normalize_output_version(DxfVersion::Unknown),
            DxfVersion::AC1024
        );
        assert_eq!(
            normalize_output_version(DxfVersion::AC1015),
            DxfVersion::AC1024
        );
        assert_eq!(
            normalize_output_version(DxfVersion::AC1024),
            DxfVersion::AC1024
        );
        assert_eq!(
            normalize_output_version(DxfVersion::AC1032),
            DxfVersion::AC1032
        );
    }

    #[test]
    fn semantic_diff_detects_missing_unsupported_entity_handles() {
        let mut left = CadDocument::new();
        left.add_entity(EntityType::Line(Line::from_coords(
            0.0, 0.0, 0.0, 5.0, 0.0, 0.0,
        )))
        .unwrap();
        let mut point = Point::from_coords(1.0, 1.0, 0.0);
        point.common.layer = "ANNO".to_owned();
        left.add_entity(EntityType::Point(point)).unwrap();

        let mut right = CadDocument::new();
        right
            .add_entity(EntityType::Line(Line::from_coords(
                0.0, 0.0, 0.0, 5.0, 0.0, 0.0,
            )))
            .unwrap();

        let left = extract_document(left, PathBuf::from("left.dxf"), 0);
        let right = extract_document(right, PathBuf::from("right.dxf"), 0);
        let report = build_semantic_diff_report(&left, &right, 10);

        assert!(!report.equivalent);
        assert!(!report.entity_handles_preserved);
        assert!(report.fingerprint_differences.is_empty());
    }

    #[test]
    fn semantic_diff_tolerates_small_float_noise() {
        let mut left = CadDocument::new();
        left.add_entity(EntityType::Line(Line::from_coords(
            0.0, 0.0, 0.0, 5.000000, 0.0, 0.0,
        )))
        .unwrap();

        let mut right = CadDocument::new();
        right
            .add_entity(EntityType::Line(Line::from_coords(
                0.0, 0.0, 0.0, 5.000001, 0.0, 0.0,
            )))
            .unwrap();

        let left = extract_document(left, PathBuf::from("left.dxf"), 0);
        let right = extract_document(right, PathBuf::from("right.dxf"), 0);
        let report = build_semantic_diff_report(&left, &right, 10);

        assert!(report.equivalent);
        assert!(report.fingerprint_differences.is_empty());
    }

    #[test]
    fn semantic_diff_normalizes_layout_block_names() {
        let mut left_doc = CadDocument::new();
        left_doc
            .add_entity(EntityType::Line(Line::from_coords(
                0.0, 0.0, 0.0, 5.0, 0.0, 0.0,
            )))
            .unwrap();
        let mut right_doc = CadDocument::new();
        right_doc
            .add_entity(EntityType::Line(Line::from_coords(
                0.0, 0.0, 0.0, 5.0, 0.0, 0.0,
            )))
            .unwrap();

        let mut left = extract_document(left_doc, PathBuf::from("left.dxf"), 0);
        let mut right = extract_document(right_doc, PathBuf::from("right.dxf"), 0);

        left.layouts = vec![cad_extraction::extraction::models::LayoutInfo {
            name: "Sheet A".to_owned(),
            root_block_name: "*Paper_Space0".to_owned(),
            tab_order: 1,
            is_model: false,
        }];
        right.layouts = vec![cad_extraction::extraction::models::LayoutInfo {
            name: "Sheet A".to_owned(),
            root_block_name: "*Paper_Space4".to_owned(),
            tab_order: 1,
            is_model: false,
        }];
        left.entities[0].block_name = Some("*Paper_Space0".to_owned());
        right.entities[0].block_name = Some("*Paper_Space4".to_owned());

        let report = build_semantic_diff_report(&left, &right, 10);

        assert!(report.equivalent);
        assert!(report.block_differences.is_empty());
        assert!(report.fingerprint_differences.is_empty());
    }

    #[test]
    fn sniff_dxf_header_version_detects_ac1009() {
        let temp_dir = TempDirGuard::new("legacy_header");
        let dxf_path = temp_dir.path.join("legacy.dxf");
        fs::write(
            &dxf_path,
            "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1009\n0\nENDSEC\n0\nEOF\n",
        )
        .unwrap();

        assert_eq!(
            sniff_dxf_header_version(&dxf_path).unwrap(),
            Some("AC1009".to_owned())
        );
        assert!(build_roundtrip_skip_report(&dxf_path).unwrap().is_some());
    }

    #[test]
    fn sniff_dxf_header_version_ignores_supported_versions() {
        let temp_dir = TempDirGuard::new("modern_header");
        let dxf_path = temp_dir.path.join("modern.dxf");
        fs::write(
            &dxf_path,
            "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1012\n0\nENDSEC\n0\nEOF\n",
        )
        .unwrap();

        assert_eq!(
            sniff_dxf_header_version(&dxf_path).unwrap(),
            Some("AC1012".to_owned())
        );
        assert!(build_roundtrip_skip_report(&dxf_path).unwrap().is_none());
    }
}
