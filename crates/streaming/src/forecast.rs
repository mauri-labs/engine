//! Predicted XZ look-ahead used only to rank optional visual tiles.
//! The returned point never authorizes movement.

use glam::Vec2;

const MAX_DT: f32 = 0.5;

/// Fixed-memory travel forecast for optional visual tile ranking.
#[derive(Default, Clone, Copy, Debug)]
pub struct TravelForecast {
    last: Option<Vec2>,
}

impl TravelForecast {
    /// Advance the forecast from a new XZ sample. Ranking hint only.
    pub fn advance(
        &mut self,
        position: Vec2,
        dt: f32,
        lead_seconds: f32,
        max_distance: f32,
        max_speed: f32,
    ) -> Vec2 {
        if !position.is_finite() {
            return finite_or_zero(self.last);
        }

        if !params_finite(dt, lead_seconds, max_distance, max_speed)
            || dt <= 0.0
            || dt > MAX_DT
            || lead_seconds < 0.0
            || max_distance < 0.0
            || max_speed < 0.0
        {
            return self.reset_to(position);
        }

        let Some(previous) = self.last.filter(|sample| sample.is_finite()) else {
            return self.reset_to(position);
        };

        let delta = position - previous;
        let distance = delta.length();
        let max_step = max_speed * dt;
        if !delta.is_finite() || !distance.is_finite() || !max_step.is_finite() || distance > max_step
        {
            return self.reset_to(position);
        }

        self.last = Some(position);

        if position == previous || lead_seconds == 0.0 || max_distance == 0.0 {
            return position;
        }

        let mut velocity = delta / dt;
        if !velocity.is_finite() {
            return self.reset_to(position);
        }
        let speed = velocity.length();
        if !speed.is_finite() || speed == 0.0 {
            return position;
        }
        if speed > max_speed {
            velocity *= max_speed / speed;
        }

        // Instantaneous heading so a reversal cannot linger into the next rank.
        let predicted = position + clamp_offset(velocity * lead_seconds, max_distance);
        if predicted.is_finite() {
            predicted
        } else {
            position
        }
    }

    fn reset_to(&mut self, position: Vec2) -> Vec2 {
        self.last = Some(position);
        position
    }
}

fn finite_or_zero(sample: Option<Vec2>) -> Vec2 {
    sample.filter(|point| point.is_finite()).unwrap_or(Vec2::ZERO)
}

fn params_finite(dt: f32, lead_seconds: f32, max_distance: f32, max_speed: f32) -> bool {
    dt.is_finite() && lead_seconds.is_finite() && max_distance.is_finite() && max_speed.is_finite()
}

fn clamp_offset(offset: Vec2, max_distance: f32) -> Vec2 {
    if !offset.is_finite() || max_distance <= 0.0 {
        return Vec2::ZERO;
    }
    let length_sq = offset.length_squared();
    if !length_sq.is_finite() {
        return Vec2::ZERO;
    }
    let max_sq = max_distance * max_distance;
    if length_sq > max_sq {
        let length = length_sq.sqrt();
        if length > 0.0 && length.is_finite() {
            return offset * (max_distance / length);
        }
        return Vec2::ZERO;
    }
    offset
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEAD: f32 = 0.5;
    const MAX_DIST: f32 = 8.0;
    const MAX_SPEED: f32 = 10.0;

    fn v(x: f32, z: f32) -> Vec2 {
        Vec2::new(x, z)
    }

    fn near(a: Vec2, b: Vec2) {
        assert!(
            a.is_finite() && b.is_finite() && (a - b).length() <= 1e-4,
            "expected {b:?}, got {a:?}"
        );
    }

    fn step(forecast: &mut TravelForecast, position: Vec2, dt: f32) -> Vec2 {
        forecast.advance(position, dt, LEAD, MAX_DIST, MAX_SPEED)
    }

    #[test]
    fn first_sample_returns_current_position() {
        let mut forecast = TravelForecast::default();
        let p = v(3.0, -2.0);
        assert_eq!(step(&mut forecast, p, 1.0 / 60.0), p);
    }

    #[test]
    fn no_motion_returns_current_position() {
        let mut forecast = TravelForecast::default();
        let p = v(1.0, 4.0);
        step(&mut forecast, p, 1.0 / 60.0);
        assert_eq!(step(&mut forecast, p, 1.0 / 60.0), p);
    }

    #[test]
    fn zero_dt_resets_to_current_position() {
        let mut forecast = TravelForecast::default();
        step(&mut forecast, v(0.0, 0.0), 1.0 / 60.0);
        step(&mut forecast, v(0.1, 0.0), 1.0 / 60.0);
        let p = v(0.2, 0.0);
        assert_eq!(forecast.advance(p, 0.0, LEAD, MAX_DIST, MAX_SPEED), p);
        assert_eq!(step(&mut forecast, p, 1.0 / 60.0), p);
    }

    #[test]
    fn inconsistent_sample_resets_to_current_position() {
        let mut forecast = TravelForecast::default();
        step(&mut forecast, v(0.0, 0.0), 1.0 / 60.0);
        step(&mut forecast, v(0.1, 0.0), 1.0 / 60.0);
        let p = v(0.2, 0.0);
        assert_eq!(forecast.advance(p, -0.016, LEAD, MAX_DIST, MAX_SPEED), p);
        assert_eq!(
            forecast.advance(p, 1.0 / 60.0, f32::NAN, MAX_DIST, MAX_SPEED),
            p
        );
        assert_eq!(forecast.advance(p, 1.0 / 60.0, LEAD, -1.0, MAX_SPEED), p);
        assert_eq!(
            forecast.advance(p, 1.0 / 60.0, LEAD, MAX_DIST, f32::INFINITY),
            p
        );
    }

    #[test]
    fn teleport_over_max_speed_dt_resets_to_current_position() {
        let mut forecast = TravelForecast::default();
        let dt = 0.1;
        step(&mut forecast, v(0.0, 0.0), dt);
        step(&mut forecast, v(0.5, 0.0), dt);
        let jumped = v(0.5 + MAX_SPEED * dt + 0.25, 0.0);
        assert_eq!(step(&mut forecast, jumped, dt), jumped);
        let next = v(jumped.x + 0.4, 0.0);
        let predicted = step(&mut forecast, next, dt);
        assert!(predicted.x > next.x);
    }

    #[test]
    fn large_dt_resets_to_current_position() {
        let mut forecast = TravelForecast::default();
        step(&mut forecast, v(0.0, 0.0), 0.1);
        step(&mut forecast, v(0.4, 0.0), 0.1);
        let p = v(0.8, 0.0);
        assert_eq!(forecast.advance(p, 0.51, LEAD, MAX_DIST, MAX_SPEED), p);
    }

    #[test]
    fn half_second_dt_still_predicts() {
        let mut forecast = TravelForecast::default();
        step(&mut forecast, v(0.0, 0.0), 0.5);
        let p = v(2.0, 0.0);
        let predicted = forecast.advance(p, 0.5, LEAD, MAX_DIST, MAX_SPEED);
        assert!(predicted.x > p.x);
        near(predicted, v(2.0 + 4.0 * LEAD, 0.0));
    }

    #[test]
    fn step_at_max_speed_is_not_a_teleport() {
        let mut forecast = TravelForecast::default();
        let dt = 0.1;
        step(&mut forecast, v(0.0, 0.0), dt);
        let p = v(MAX_SPEED * dt, 0.0);
        let predicted = step(&mut forecast, p, dt);
        assert!(predicted.x > p.x);
    }

    #[test]
    fn predicts_ahead_along_motion() {
        let mut forecast = TravelForecast::default();
        let dt = 0.1;
        step(&mut forecast, v(0.0, 0.0), dt);
        let p = v(1.0, 0.0);
        let predicted = step(&mut forecast, p, dt);
        assert!(predicted.x > p.x);
        near(predicted, v(1.0 + 10.0 * LEAD, 0.0));
        assert!((predicted - p).length() <= MAX_DIST + 1e-4);
    }

    #[test]
    fn immediate_reverse_on_reversal() {
        let mut forecast = TravelForecast::default();
        let dt = 0.1;
        step(&mut forecast, v(0.0, 0.0), dt);
        step(&mut forecast, v(0.8, 0.0), dt);
        step(&mut forecast, v(1.6, 0.0), dt);
        let p = v(0.8, 0.0);
        let predicted = step(&mut forecast, p, dt);
        assert!(
            predicted.x < p.x,
            "forecast should flip immediately, got {predicted:?}"
        );
        let q = v(0.8, 0.4);
        step(&mut forecast, q, dt);
        let r = v(0.8, -0.4);
        let reversed = step(&mut forecast, r, dt);
        assert!(
            reversed.y < r.y,
            "forecast should flip on Z immediately, got {reversed:?}"
        );
    }

    #[test]
    fn clamp_offset_to_max_distance() {
        let mut forecast = TravelForecast::default();
        let dt = 0.1;
        step(&mut forecast, v(0.0, 0.0), dt);
        let p = v(1.0, 0.0);
        let predicted = forecast.advance(p, dt, 4.0, 1.5, MAX_SPEED);
        let offset = (predicted - p).length();
        assert!(
            offset <= 1.5 + 1e-4,
            "offset {offset} exceeded max_distance"
        );
        assert!(offset > 1.4);
    }

    #[test]
    fn clamp_offset_is_euclidean_on_diagonal_motion() {
        let mut forecast = TravelForecast::default();
        let dt = 0.1;
        step(&mut forecast, v(0.0, 0.0), dt);
        let p = v(0.6, 0.8);
        let predicted = forecast.advance(p, dt, 4.0, 1.5, MAX_SPEED);
        let offset = predicted - p;
        assert!((offset.length() - 1.5).abs() < 1e-5);
        assert!(offset.x > 0.0 && offset.y > 0.0);
    }

    #[test]
    fn zero_lead_or_distance_returns_current_position() {
        let mut forecast = TravelForecast::default();
        let dt = 0.1;
        step(&mut forecast, v(0.0, 0.0), dt);
        let p = v(0.5, 0.0);
        assert_eq!(forecast.advance(p, dt, 0.0, MAX_DIST, MAX_SPEED), p);
        let q = v(1.0, 0.0);
        assert_eq!(forecast.advance(q, dt, LEAD, 0.0, MAX_SPEED), q);
    }

    #[test]
    fn idle_does_not_drift() {
        let mut forecast = TravelForecast::default();
        let dt = 1.0 / 60.0;
        step(&mut forecast, v(0.0, 0.0), dt);
        step(&mut forecast, v(0.1, 0.0), dt);
        let idle = v(0.1, 0.0);
        for _ in 0..8 {
            assert_eq!(step(&mut forecast, idle, dt), idle);
        }
    }

    #[test]
    fn finite_guard_returns_finite_point() {
        let mut forecast = TravelForecast::default();
        let last = v(2.0, 3.0);
        step(&mut forecast, last, 1.0 / 60.0);
        let bad = forecast.advance(v(f32::NAN, 3.0), 1.0 / 60.0, LEAD, MAX_DIST, MAX_SPEED);
        assert!(bad.is_finite());
        near(bad, last);
        let inf = forecast.advance(v(f32::INFINITY, 0.0), 1.0 / 60.0, LEAD, MAX_DIST, MAX_SPEED);
        assert!(inf.is_finite());
        let dt_nan = forecast.advance(last, f32::NAN, LEAD, MAX_DIST, MAX_SPEED);
        assert!(dt_nan.is_finite());
        assert_eq!(dt_nan, last);
        let resumed = step(&mut forecast, v(2.1, 3.0), 1.0 / 60.0);
        assert!(resumed.is_finite());
    }

    #[test]
    fn varying_fps_yields_similar_prediction() {
        fn run(fps: f32) -> Vec2 {
            let mut forecast = TravelForecast::default();
            let dt = 1.0 / fps;
            let speed = 4.0;
            let mut p = v(0.0, 0.0);
            let mut predicted = p;
            let frames = fps as i32;
            for i in 0..=frames {
                p = v(speed * dt * i as f32, 0.0);
                predicted = forecast.advance(p, dt, LEAD, MAX_DIST, MAX_SPEED);
            }
            predicted
        }
        let a = run(30.0);
        let b = run(60.0);
        let c = run(120.0);
        near(a, v(6.0, 0.0));
        near(a, b);
        near(b, c);
        assert!(a.x > 4.0 && b.x > 4.0 && c.x > 4.0);
    }

    #[test]
    fn copy_clone_debug_default_are_usable() {
        let mut forecast = TravelForecast::default();
        let dt = 0.1;
        step(&mut forecast, v(0.0, 0.0), dt);
        step(&mut forecast, v(0.5, 0.0), dt);
        let mut copied = forecast;
        let cloned = forecast.clone();
        let reversed = step(&mut copied, v(0.0, 0.0), dt);
        assert!(reversed.x < 0.0);
        let continued = step(&mut forecast, v(1.0, 0.0), dt);
        assert!(continued.x > 1.0);
        let _ = format!("{forecast:?}{copied:?}{cloned:?}");
    }
}
