use std::path::Path;

use cad_extraction::extraction::extractor::extract_file;

#[test]
fn sample_dxf_has_extracted_bounds() {
    let path = Path::new("data/Floor plan.dxf");
    let drawing = extract_file(path).expect("sample DXF should parse");
    let bounds = drawing.bounds.expect("sample drawing should have bounds");

    assert!(bounds.width() > 0.0);
    assert!(bounds.height() > 0.0);
}
