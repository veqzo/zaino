use gpui::{Bounds, Pixels, Size, point, px, size};

use super::{fit_window_bounds, window_fit};

fn default_size() -> Size<Pixels> {
    size(px(1280.0), px(800.0))
}

fn min_size() -> Size<Pixels> {
    size(px(1024.0), px(700.0))
}

#[test]
fn large_work_area_keeps_the_default_size_centred() {
    let work_area = Bounds::new(point(px(0.0), px(0.0)), size(px(1920.0), px(1080.0)));
    let fit = window_fit(work_area, default_size(), min_size());

    assert_eq!(
        fit.bounds,
        Bounds::new(point(px(320.0), px(140.0)), size(px(1280.0), px(800.0)))
    );
    assert_eq!(fit.min_size, size(px(1024.0), px(700.0)));
}

#[test]
fn small_work_area_at_150_percent_fits_the_1280x688_work_area() {
    // 1920x1080 at 150 % has a 1280x688 logical work area after the taskbar.
    let work_area = Bounds::new(point(px(0.0), px(0.0)), size(px(1280.0), px(688.0)));
    let fit = window_fit(work_area, default_size(), min_size());

    assert_eq!(
        fit.bounds,
        Bounds::new(point(px(0.0), px(0.0)), size(px(1280.0), px(688.0)))
    );
    assert_eq!(fit.min_size, size(px(1024.0), px(688.0)));
}

#[test]
fn work_area_offset_is_kept_when_centring() {
    let work_area = Bounds::new(point(px(1920.0), px(40.0)), size(px(2560.0), px(1400.0)));
    let fit = window_fit(work_area, default_size(), min_size());

    assert_eq!(
        fit.bounds,
        Bounds::new(
            point(px(1920.0 + 640.0), px(40.0 + 300.0)),
            size(px(1280.0), px(800.0)),
        )
    );
}

#[test]
fn work_area_smaller_than_the_minimum_caps_both_sizes() {
    let work_area = Bounds::new(point(px(100.0), px(20.0)), size(px(900.0), px(600.0)));
    let fit = window_fit(work_area, default_size(), min_size());

    assert_eq!(fit.bounds, work_area);
    assert_eq!(fit.min_size, size(px(900.0), px(600.0)));
}

#[test]
fn scale_change_fits_bounds_and_moves_them_inside_the_work_area() {
    let work_area = Bounds::new(point(px(0.0), px(0.0)), size(px(1280.0), px(688.0)));
    let bounds = Bounds::new(point(px(320.0), px(120.0)), size(px(1280.0), px(800.0)));
    let fitted = fit_window_bounds(bounds, work_area, min_size(), true);

    assert_eq!(
        fitted,
        Bounds::new(point(px(0.0), px(0.0)), size(px(1280.0), px(688.0)))
    );
}

#[test]
fn same_scale_move_keeps_the_origin_while_the_size_fits() {
    let work_area = Bounds::new(point(px(0.0), px(0.0)), size(px(1920.0), px(1080.0)));
    let bounds = Bounds::new(point(px(1500.0), px(100.0)), size(px(1280.0), px(800.0)));

    assert_eq!(
        fit_window_bounds(bounds, work_area, min_size(), false),
        bounds
    );
}

#[test]
fn bounds_smaller_than_the_minimum_grow_and_stay_inside_the_work_area() {
    let work_area = Bounds::new(point(px(0.0), px(0.0)), size(px(1280.0), px(688.0)));
    let bounds = Bounds::new(point(px(300.0), px(200.0)), size(px(800.0), px(500.0)));
    let fitted = fit_window_bounds(bounds, work_area, min_size(), false);

    assert_eq!(
        fitted,
        Bounds::new(point(px(256.0), px(0.0)), size(px(1024.0), px(688.0)))
    );
}
