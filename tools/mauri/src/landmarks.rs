//! Orthographic sketch landmarks: map pixels and depth to +Y-up model points.
//!
//! Pixel `v` increases downward. Screen-up metres therefore decrease `v`.

use anyhow::{ensure, Context, Result};
use serde_json::{json, Map, Value};
use std::collections::HashSet;

const MAX_POINTS: usize = 512;
const TOP_KEYS: &[&str] = &["origin", "pixelsPerMeter", "yaw", "elevation", "points"];
const POINT_KEYS: &[&str] = &["id", "pixel", "depth", "actual"];

/// Convert orthographic sketch landmarks to model-space positions.
pub fn run(args: &Value) -> Result<Value> {
    let obj = args.as_object().context("Expected arguments object")?;
    reject_unknown(obj, TOP_KEYS, "arguments")?;

    let origin = finite_pair(obj.get("origin"), "origin")?;
    let pixels_per_meter = finite_number(obj.get("pixelsPerMeter"), "pixelsPerMeter")?;
    ensure!(pixels_per_meter > 0.0, "pixelsPerMeter must be positive");
    let yaw = optional_finite(obj.get("yaw"), "yaw")?;
    let elevation = optional_finite(obj.get("elevation"), "elevation")?;
    let frame = camera_frame(yaw, elevation);

    let points = obj
        .get("points")
        .and_then(Value::as_array)
        .context("points must be an array")?;
    ensure!(
        (1..=MAX_POINTS).contains(&points.len()),
        "points must contain 1..={MAX_POINTS} landmarks"
    );

    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(points.len());
    for (index, point) in points.iter().enumerate() {
        let label = format!("points[{index}]");
        let mapped = map_point(point, &label, origin, pixels_per_meter, &frame, &mut seen)?;
        out.push(mapped);
    }
    Ok(json!({ "points": out }))
}

struct Frame {
    right: [f64; 3],
    up: [f64; 3],
    depth: [f64; 3],
}

fn camera_frame(yaw: f64, elevation: f64) -> Frame {
    let (sin_yaw, cos_yaw) = yaw.sin_cos();
    let (sin_elev, cos_elev) = elevation.sin_cos();
    // Screen right R = cos(yaw)*X + sin(yaw)*Z; forward F = -sin(yaw)*X + cos(yaw)*Z.
    let right = [cos_yaw, 0.0, sin_yaw];
    let forward = [-sin_yaw, 0.0, cos_yaw];
    // Screen up U = cos(elev)*Y - sin(elev)*F; depth toward camera D = sin(elev)*Y + cos(elev)*F.
    let up = [-sin_elev * forward[0], cos_elev, -sin_elev * forward[2]];
    let depth = [cos_elev * forward[0], sin_elev, cos_elev * forward[2]];
    Frame { right, up, depth }
}

fn map_point(
    point: &Value,
    label: &str,
    origin: [f64; 2],
    pixels_per_meter: f64,
    frame: &Frame,
    seen: &mut HashSet<String>,
) -> Result<Value> {
    let obj = point
        .as_object()
        .with_context(|| format!("{label} must be an object"))?;
    reject_unknown(obj, POINT_KEYS, label)?;

    let id = obj
        .get("id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .with_context(|| format!("{label}.id must be a nonempty string"))?;
    ensure!(seen.insert(id.to_string()), "Duplicate landmark id {id}");

    let pixel = finite_pair(obj.get("pixel"), &format!("{label}.pixel"))?;
    let depth = finite_number(obj.get("depth"), &format!("{label}.depth"))?;
    let position = unproject(pixel, depth, origin, pixels_per_meter, frame);
    ensure!(
        position.iter().all(|c| c.is_finite()),
        "{label}: nonfinite position"
    );

    let mut mapped = Map::new();
    mapped.insert("id".into(), Value::String(id.to_string()));
    mapped.insert("position".into(), json!(position));

    if let Some(actual_value) = obj.get("actual") {
        let actual = finite_triple(Some(actual_value), &format!("{label}.actual"))?;
        let projected = project(actual, origin, pixels_per_meter, frame);
        ensure!(
            projected.iter().all(|c| c.is_finite()),
            "{label}: nonfinite projected pixel"
        );
        let error_px = ((projected[0] - pixel[0]).hypot(projected[1] - pixel[1])).abs();
        ensure!(error_px.is_finite(), "{label}: nonfinite errorPx");
        mapped.insert("projected".into(), json!(projected));
        mapped.insert("errorPx".into(), json!(error_px));
    }

    Ok(Value::Object(mapped))
}

fn unproject(
    pixel: [f64; 2],
    depth: f64,
    origin: [f64; 2],
    pixels_per_meter: f64,
    frame: &Frame,
) -> [f64; 3] {
    let right_m = (pixel[0] - origin[0]) / pixels_per_meter;
    let up_m = (origin[1] - pixel[1]) / pixels_per_meter;
    [
        right_m * frame.right[0] + up_m * frame.up[0] + depth * frame.depth[0],
        right_m * frame.right[1] + up_m * frame.up[1] + depth * frame.depth[1],
        right_m * frame.right[2] + up_m * frame.up[2] + depth * frame.depth[2],
    ]
}

fn project(position: [f64; 3], origin: [f64; 2], pixels_per_meter: f64, frame: &Frame) -> [f64; 2] {
    let right_m = dot(position, frame.right);
    let up_m = dot(position, frame.up);
    [
        origin[0] + right_m * pixels_per_meter,
        origin[1] - up_m * pixels_per_meter,
    ]
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn reject_unknown(map: &Map<String, Value>, allowed: &[&str], label: &str) -> Result<()> {
    for key in map.keys() {
        ensure!(
            allowed.contains(&key.as_str()),
            "{label}: unknown field {key}"
        );
    }
    Ok(())
}

fn optional_finite(value: Option<&Value>, label: &str) -> Result<f64> {
    match value {
        None => Ok(0.0),
        Some(v) => finite_number(Some(v), label),
    }
}

fn finite_number(value: Option<&Value>, label: &str) -> Result<f64> {
    value
        .and_then(Value::as_f64)
        .filter(|n| n.is_finite())
        .with_context(|| format!("{label} must be a finite number"))
}

fn finite_pair(value: Option<&Value>, label: &str) -> Result<[f64; 2]> {
    finite_components(value, label)
}

fn finite_triple(value: Option<&Value>, label: &str) -> Result<[f64; 3]> {
    finite_components(value, label)
}

fn finite_components<const N: usize>(value: Option<&Value>, label: &str) -> Result<[f64; N]> {
    let array = value
        .and_then(Value::as_array)
        .with_context(|| format!("{label} must be an array of {N} numbers"))?;
    ensure!(array.len() == N, "{label} must be an array of {N} numbers");
    let mut out = [0.0; N];
    for (i, item) in array.iter().enumerate() {
        out[i] = finite_number(Some(item), label)?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn approx(a: f64, b: f64) {
        assert!((a - b).abs() < 1e-9, "{a} != {b}");
    }

    fn approx_vec(got: &Value, expected: &[f64]) {
        let arr = got.as_array().expect("array");
        assert_eq!(arr.len(), expected.len());
        for (g, e) in arr.iter().zip(expected) {
            approx(g.as_f64().expect("number"), *e);
        }
    }

    #[test]
    fn axis_aligned_maps_screen_right_up_and_depth() {
        let out = run(&json!({
            "origin": [100.0, 200.0],
            "pixelsPerMeter": 10.0,
            "points": [
                {"id": "right", "pixel": [110.0, 200.0], "depth": 0.0},
                {"id": "up", "pixel": [100.0, 190.0], "depth": 0.0},
                {"id": "depth", "pixel": [100.0, 200.0], "depth": 2.0},
                {
                    "id": "origin",
                    "pixel": [100.0, 200.0],
                    "depth": 0.0,
                    "actual": [0.0, 0.0, 0.0]
                }
            ]
        }))
        .expect("axis landmarks");

        let points = out["points"].as_array().unwrap();
        assert_eq!(points[0]["id"], "right");
        approx_vec(&points[0]["position"], &[1.0, 0.0, 0.0]);
        assert!(points[0].get("projected").is_none());
        assert!(points[0].get("errorPx").is_none());

        approx_vec(&points[1]["position"], &[0.0, 1.0, 0.0]);
        approx_vec(&points[2]["position"], &[0.0, 0.0, 2.0]);
        approx_vec(&points[3]["position"], &[0.0, 0.0, 0.0]);
        approx_vec(&points[3]["projected"], &[100.0, 200.0]);
        approx(points[3]["errorPx"].as_f64().unwrap(), 0.0);
    }

    #[test]
    fn angled_roundtrip_recovers_position_and_reports_pixel_error() {
        let yaw = std::f64::consts::FRAC_PI_3;
        let elevation = std::f64::consts::FRAC_PI_6;
        let actual = [1.5, -0.75, 2.25];
        let origin = [40.0, 80.0];
        let ppm = 25.0;

        let (sin_yaw, cos_yaw) = yaw.sin_cos();
        let (sin_elev, cos_elev) = elevation.sin_cos();
        let right = [cos_yaw, 0.0, sin_yaw];
        let forward = [-sin_yaw, 0.0, cos_yaw];
        let up = [-sin_elev * forward[0], cos_elev, -sin_elev * forward[2]];
        let depth_axis = [cos_elev * forward[0], sin_elev, cos_elev * forward[2]];
        let depth =
            actual[0] * depth_axis[0] + actual[1] * depth_axis[1] + actual[2] * depth_axis[2];
        let pixel = [
            origin[0] + ppm * (actual[0] * right[0] + actual[1] * right[1] + actual[2] * right[2]),
            origin[1] - ppm * (actual[0] * up[0] + actual[1] * up[1] + actual[2] * up[2]),
        ];

        let recovered = run(&json!({
            "origin": origin,
            "pixelsPerMeter": ppm,
            "yaw": yaw,
            "elevation": elevation,
            "points": [{
                "id": "nose",
                "pixel": pixel,
                "depth": depth,
                "actual": actual
            }]
        }))
        .expect("angled roundtrip");

        let point = &recovered["points"][0];
        approx_vec(&point["position"], &actual);
        approx_vec(&point["projected"], &pixel);
        approx(point["errorPx"].as_f64().unwrap(), 0.0);

        let shifted = run(&json!({
            "origin": origin,
            "pixelsPerMeter": ppm,
            "yaw": yaw,
            "elevation": elevation,
            "points": [{
                "id": "nose",
                "pixel": [pixel[0] + 3.0, pixel[1] + 4.0],
                "depth": depth,
                "actual": actual
            }]
        }))
        .expect("shifted sketch pixel");
        approx(shifted["points"][0]["errorPx"].as_f64().unwrap(), 5.0);
        approx_vec(&shifted["points"][0]["projected"], &pixel);
    }

    #[test]
    fn malformed_inputs_are_rejected() {
        let valid_point = json!({"id": "a", "pixel": [0.0, 0.0], "depth": 0.0});
        let base = json!({
            "origin": [0.0, 0.0],
            "pixelsPerMeter": 1.0,
            "points": [valid_point.clone()]
        });

        let cases = [
            json!(null),
            json!({"pixelsPerMeter": 1.0, "points": [valid_point.clone()]}),
            json!({"origin": [0.0, 0.0], "points": [valid_point.clone()]}),
            json!({"origin": [0.0], "pixelsPerMeter": 1.0, "points": [valid_point.clone()]}),
            json!({"origin": [0.0, 0.0], "pixelsPerMeter": 0.0, "points": [valid_point.clone()]}),
            json!({"origin": [0.0, 0.0], "pixelsPerMeter": -2.0, "points": [valid_point.clone()]}),
            json!({"origin": [0.0, 0.0], "pixelsPerMeter": 1.0, "yaw": "0", "points": [valid_point.clone()]}),
            json!({"origin": [0.0, 0.0], "pixelsPerMeter": 1.0, "points": []}),
            json!({"origin": [0.0, 0.0], "pixelsPerMeter": 1.0, "points": [{"id": "", "pixel": [0.0, 0.0], "depth": 0.0}]}),
            json!({"origin": [0.0, 0.0], "pixelsPerMeter": 1.0, "points": [
                {"id": "a", "pixel": [0.0, 0.0], "depth": 0.0},
                {"id": "a", "pixel": [1.0, 0.0], "depth": 0.0}
            ]}),
            json!({"origin": [0.0, 0.0], "pixelsPerMeter": 1.0, "points": [{"id": "a", "pixel": [0.0], "depth": 0.0}]}),
            json!({"origin": [0.0, 0.0], "pixelsPerMeter": 1.0, "points": [{"id": "a", "pixel": [0.0, 0.0], "depth": 0.0, "actual": [1.0, 2.0]}]}),
            json!({"origin": [0.0, 0.0], "pixelsPerMeter": 1.0, "points": [{"id": "a", "pixel": [0.0, 0.0], "depth": 0.0, "extra": 1}]}),
            json!({"origin": [0.0, 0.0], "pixelsPerMeter": 1.0, "pixels_per_meter": 1.0, "points": [valid_point.clone()]}),
        ];
        for case in cases {
            assert!(run(&case).is_err(), "expected rejection for {case}");
        }

        let mut too_many = base.clone();
        too_many["points"] = Value::Array(
            (0..513)
                .map(|i| json!({"id": format!("p{i}"), "pixel": [0.0, 0.0], "depth": 0.0}))
                .collect(),
        );
        assert!(run(&too_many).is_err());

        let mut defaults = base;
        defaults.as_object_mut().unwrap().remove("yaw");
        run(&defaults).expect("yaw and elevation default to 0");
    }
}
