use cad_extraction::extraction::models::{Bounds2D, Point2};

#[test]
fn bounds_expand_to_include_points() {
    let mut bounds = Bounds2D::from_point(Point2::new(2.0, 3.0));
    bounds.include_point(Point2::new(-1.0, 8.0));
    bounds.include_point(Point2::new(5.0, -4.0));

    assert_eq!(bounds.min, Point2::new(-1.0, -4.0));
    assert_eq!(bounds.max, Point2::new(5.0, 8.0));
    assert_eq!(bounds.width(), 6.0);
    assert_eq!(bounds.height(), 12.0);
}
