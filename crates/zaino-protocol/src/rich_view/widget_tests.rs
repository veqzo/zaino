use super::*;
use serde_json::json;

#[expect(
    clippy::needless_pass_by_value,
    reason = "test helper takes ownership of the widgets JSON it wraps"
)]
fn view(widgets: serde_json::Value) -> serde_json::Value {
    json!({"version": 1, "title": "Report", "widgets": widgets})
}

#[test]
fn chart_and_tabs_are_valid_widgets_with_plain_text() {
    let chart = json!({
        "type": "chart",
        "unit": "s",
        "bars": [
            {"label": "zaino", "value": 94},
            {"label": "zaino-daemon", "value": 46.5},
            {"label": "zaino-harness", "value": 0},
            {"label": "zaino-config", "value": -1.25}
        ]
    });
    let tabs = json!({
        "type": "tabs",
        "tabs": [
            {"label": "Time", "widgets": [chart.clone()]},
            {"label": "Detail", "widgets": [{"type": "callout", "text": "ok"}]}
        ]
    });
    let parsed = parse_view(&view(json!([chart, tabs]))).expect("valid chart and tabs");
    assert_eq!(parsed.widgets.len(), 2);
    let text = parsed.text();
    assert!(text.contains("zaino: 94s"), "{text}");
    assert!(text.contains("zaino-config: -1.25s"), "{text}");
    assert!(text.contains("Time\n"), "{text}");
    assert!(text.contains("Detail\nok"), "{text}");
}

#[test]
fn chart_rejects_bad_bars() {
    for bars in [
        json!([]),
        json!(
            (0..=32)
                .map(|i| json!({"label": format!("b{i}"), "value": i}))
                .collect::<Vec<_>>()
        ),
        json!([{"label": "", "value": 1}]),
        json!([{"label": "a", "value": "1"}]),
        json!([{"label": "a", "value": 1, "color": "red"}]),
    ] {
        let data = view(json!([{"type": "chart", "bars": bars}]));
        assert!(parse_view(&data).is_err(), "{bars}");
    }
    assert!(
        parse_view(&view(
            json!([{"type": "chart", "bars": [{"label": "a", "value": 1}], "unit": ""}])
        ))
        .is_err()
    );
}

#[test]
fn tabs_reject_bad_shapes_and_bounds() {
    let leaf = json!({"type": "callout", "text": "ok"});
    let tabs = |value: serde_json::Value| view(json!([value]));
    assert!(parse_view(&tabs(json!({"type": "tabs", "tabs": []}))).is_err());
    assert!(
        parse_view(&tabs(json!({
            "type": "tabs",
            "tabs": (0..9).map(|i| json!({"label": format!("T{i}"), "widgets": [leaf]})).collect::<Vec<_>>()
        })))
        .is_err()
    );
    assert!(
        parse_view(&tabs(json!({
            "type": "tabs",
            "tabs": [{"label": "Empty", "widgets": []}]
        })))
        .is_err()
    );
    assert!(
        parse_view(&tabs(json!({
            "type": "tabs",
            "tabs": [{"label": "", "widgets": [leaf]}]
        })))
        .is_err()
    );
}

#[test]
fn tabs_bound_depth_and_total_widgets() {
    let leaf = json!({"type": "callout", "text": "ok"});
    let level = |child: serde_json::Value| json!({"type": "tabs", "tabs": [{"label": "T", "widgets": [child]}]});
    let three = level(level(level(leaf.clone())));
    assert!(parse_view(&view(json!([three]))).is_ok());
    let four = level(level(level(level(leaf))));
    let error = parse_view(&view(json!([four]))).unwrap_err();
    assert!(error.contains("tabs nest"), "{error}");

    let mut widgets = vec![
        json!({"type": "tabs", "tabs": [{"label": "T", "widgets": [{"type":"callout","text":"ok"}]}]}),
    ];
    widgets.extend((0..63).map(|i| json!({"type": "callout", "text": format!("n{i}")})));
    let error = parse_view(&view(serde_json::Value::Array(widgets))).unwrap_err();
    assert!(error.contains("64"), "{error}");
}
