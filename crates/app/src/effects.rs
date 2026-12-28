//! Fixed-step tyre marks, dust, oil spray and boost plumes.
//! One emitter per wheel. Distances are world metres. No game types.

use std::cell::Cell;

use engine_render::{Camera, Entity};
use glam::{Quat, Vec3};

use crate::shadows::entity;

pub const EFFECT_ASSETS: [&str; 4] = ["rubber", "plume", "earth", "slick"];

const MARK_LIMIT: [usize; 3] = [90, 180, 320];
const PARTICLE_LIMIT: [usize; 3] = [28, 60, 112];
const CREDIT_RATE: [f32; 3] = [0.19, 0.32, 0.48];
const MARK_LIFE: f32 = 60.0 * 24.0;
const MARK_FADE: f32 = 240.0;

fn clamp01(x: f32) -> f32 {
    x.clamp(0.0, 1.0)
}

fn quality_index(quality: u8) -> usize {
    quality.min(2) as usize
}

fn hypot2(x: f32, z: f32) -> f32 {
    (x * x + z * z).sqrt()
}

#[derive(Clone, Copy)]
struct Tire {
    credit: f32,
    on: bool,
    oily: bool,
    x: f32,
    z: f32,
}

impl Default for Tire {
    fn default() -> Self {
        Self {
            credit: 0.0,
            on: false,
            oily: false,
            x: 0.0,
            z: 0.0,
        }
    }
}

struct Mark {
    id: String,
    born: f32,
    opacity: f32,
    position: [f32; 3],
    scale: [f32; 3],
    rotation: [f32; 4],
}

struct Particle {
    id: String,
    born: f32,
    life: f32,
    x: f32,
    y: f32,
    z: f32,
    vx: f32,
    vz: f32,
    vy: Option<f32>,
    roll: f32,
    radius: f32,
    opacity: f32,
    tint: [f32; 3],
}

/// Skid rubber, loose-surface debris and camera-facing plumes.
pub struct TireEffects {
    quality: Cell<u8>,
    tires: Vec<[Tire; 4]>,
    marks: Vec<Mark>,
    particles: Vec<Particle>,
    serial: u32,
    tick: f32,
    rng: u32,
}

impl Default for TireEffects {
    fn default() -> Self {
        Self {
            quality: Cell::new(2),
            tires: Vec::new(),
            marks: Vec::new(),
            particles: Vec::new(),
            serial: 0,
            tick: -1.0,
            rng: 0xC0FFEE,
        }
    }
}

impl TireEffects {
    pub fn reset(&mut self) {
        self.tires.clear();
        self.marks.clear();
        self.particles.clear();
        self.serial = 0;
        self.tick = -1.0;
    }

    fn rand(&mut self) -> f32 {
        self.rng = self.rng.wrapping_mul(1664525).wrapping_add(1013904223);
        (self.rng >> 8) as f32 / 16_777_216.0
    }

    fn next_id(&mut self, prefix: &str) -> String {
        let id = format!("{prefix}{}", self.serial);
        self.serial = self.serial.wrapping_add(1);
        id
    }

    /// Sample every supplied car once per player tick. `frames[0]` is the player.
    pub fn update(&mut self, frames: &[[f32; 36]], poses: &[[f32; 41]], flour: bool) {
        let Some(player) = frames.first() else {
            return;
        };
        let tick = player[11];
        if self.tick == tick {
            return;
        }
        self.tick = tick;
        self.marks.retain(|mark| tick - mark.born < MARK_LIFE);
        self.particles
            .retain(|particle| tick - particle.born < particle.life);
        let n = frames.len().min(poses.len());
        if self.tires.len() < n {
            self.tires.resize(n, [Tire::default(); 4]);
        }
        for slot in 0..n {
            self.sample(slot, &frames[slot], &poses[slot], flour);
        }
        let quality = quality_index(self.quality.get());
        let marks = MARK_LIMIT[quality];
        if self.marks.len() > marks {
            self.marks.drain(0..self.marks.len() - marks);
        }
        let particles = PARTICLE_LIMIT[quality];
        if self.particles.len() > particles {
            self.particles.drain(0..self.particles.len() - particles);
        }
    }

    fn sample(&mut self, slot: usize, frame: &[f32; 36], pose: &[f32; 41], flour: bool) {
        let quality = quality_index(self.quality.get());
        let speed = hypot2(frame[7], frame[9]);
        for i in 0..4 {
            let k = 15 + 6 * i;
            let load = frame[k + 1];
            let surface = frame[k + 2];
            let skid = clamp01((frame[k].abs() - 1.6) / 4.0);
            let oily = surface == 4.0;
            if oily && !self.tires[slot][i].oily && speed > 2.0 && load > 0.0 {
                let hub = 7 * (i + 1);
                let side = if i % 2 == 1 { 1.0 } else { -1.0 };
                for j in 0..3 + quality {
                    let kick = side * (2.0 + self.rand() * 5.0);
                    let vy = 1.6 + self.rand() * 3.2;
                    let radius = 0.21 + self.rand() * 0.25;
                    let id = self.next_id("oil-drop-");
                    self.particles.push(Particle {
                        id,
                        born: self.tick,
                        life: 12.0 * vy,
                        x: pose[hub],
                        y: (pose[hub + 1] - 0.18).max(0.06),
                        z: pose[hub + 2],
                        vx: frame[7] * 0.56 - pose[37] * kick,
                        vz: frame[9] * 0.56 + pose[35] * kick,
                        vy: Some(vy),
                        roll: 0.0,
                        radius,
                        opacity: 1.0,
                        tint: if j % 3 != 0 {
                            [0.045, 0.021, 0.077]
                        } else {
                            [0.53, 0.26, 0.86]
                        },
                    });
                }
            }
            self.tires[slot][i].oily = oily;
            let loose = surface == 0.0 || surface == 2.0;
            if speed <= 3.0 || load <= 0.0 || (!loose && (surface != 1.0 || skid == 0.0)) {
                self.tires[slot][i].on = false;
                self.tires[slot][i].credit = 0.0;
                continue;
            }
            let offset = 7 * (i + 1);
            let x = pose[offset];
            let z = pose[offset + 2];
            let strength = clamp01(load / 350.0) * clamp01((speed - 3.0) / 9.0);
            if !loose {
                let dx = x - self.tires[slot][i].x;
                let dz = z - self.tires[slot][i].z;
                let length = hypot2(dx, dz);
                if self.tires[slot][i].on && length < 2.0 {
                    if length >= 0.68 {
                        let yaw = dx.atan2(dz);
                        let rotation = Quat::from_rotation_y(yaw).to_array();
                        let id = self.next_id("r");
                        self.marks.push(Mark {
                            id,
                            born: self.tick,
                            opacity: (0.2 + 0.56 * skid) * strength,
                            position: [x - dx / 2.0, 0.009, z - dz / 2.0],
                            scale: [0.3, 1.0, length + 0.005],
                            rotation,
                        });
                        self.tires[slot][i].x = x;
                        self.tires[slot][i].z = z;
                    }
                } else {
                    self.tires[slot][i].x = x;
                    self.tires[slot][i].z = z;
                }
            }
            self.tires[slot][i].on = !loose;
            // Keep plumes light and short. Front tires raise less dust than the rears.
            let amount = (if loose { 0.72 + 0.28 * skid } else { skid })
                * strength
                * if i < 2 { 0.55 } else { 1.0 };
            self.tires[slot][i].credit += amount * CREDIT_RATE[quality];
            if self.tires[slot][i].credit < 1.0 {
                continue;
            }
            self.tires[slot][i].credit -= 1.0;
            let y = if loose {
                (pose[offset + 1] - 0.3).max(0.0)
            } else {
                0.0
            };
            let side = if i % 2 == 1 { 1.0 } else { -1.0 };
            let sand = surface == 2.0;
            let kick = side * (0.6 + self.rand());
            let vx = frame[7] * 0.08 - pose[37] * kick;
            let vz = frame[9] * 0.08 + pose[35] * kick;
            let roll = self.rand() * std::f32::consts::PI;
            let life = (if loose { 42.0 } else { 34.0 }) + self.rand() * 13.0;
            let tint = if sand && flour {
                [1.0, 0.96, 0.83]
            } else if sand {
                if self.rand() < 0.65 {
                    [1.0, 0.87, 0.6]
                } else {
                    [0.58, 0.29, 0.1]
                }
            } else if loose {
                [0.34, 0.18, 0.078]
            } else {
                [0.84, 0.87, 0.89]
            };
            let radius = (if loose { 2.85 } else { 1.98 }) + self.rand() * 0.65;
            let opacity = (if loose { 0.9 } else { 0.38 }) * (0.55 + 0.45 * amount);
            let id = self.next_id("p");
            self.particles.push(Particle {
                id,
                born: self.tick,
                life,
                x,
                y,
                z,
                vx,
                vz,
                vy: None,
                roll,
                radius,
                opacity,
                tint,
            });
            if loose {
                let vy = 1.3 + self.rand() * 2.5;
                let tint = if sand && flour {
                    [1.0, 0.96, 0.83]
                } else if sand {
                    [0.44, 0.26, 0.09]
                } else if self.rand() < 0.5 {
                    [0.17, 0.22, 0.035]
                } else {
                    [0.15, 0.074, 0.024]
                };
                let radius = 0.055 + self.rand() * 0.08;
                let id = self.next_id("e");
                self.particles.push(Particle {
                    id,
                    born: self.tick,
                    life: 12.0 * vy,
                    x,
                    y,
                    z,
                    vx: vx * 2.0 - frame[7] * 0.32,
                    vz: vz * 2.0 - frame[9] * 0.32,
                    vy: Some(vy),
                    roll: 0.0,
                    radius,
                    opacity: 1.0,
                    tint,
                });
            }
        }
    }

    /// Marks first, then boost jets, then live particles. `quality` is 0, 1 or 2.
    pub fn append(
        &self,
        out: &mut Vec<Entity>,
        camera: &Camera,
        aspect: f32,
        quality: u8,
        jets: &[([f32; 41], [f32; 4])],
    ) {
        self.quality.set(quality.min(2));
        let quality = quality_index(quality);
        let mark_skip = self.marks.len().saturating_sub(MARK_LIMIT[quality]);
        for mark in self.marks.iter().skip(mark_skip) {
            if !crate::shadows::visible(camera, aspect, mark.position, mark.scale[2]) {
                continue;
            }
            let opacity = mark.opacity * clamp01((MARK_LIFE - (self.tick - mark.born)) / MARK_FADE);
            out.push(entity(
                mark.id.clone(),
                "rubber",
                mark.position,
                mark.rotation,
                mark.scale,
                [0.012, 0.012, 0.015, opacity],
            ));
        }
        let particle_skip = self.particles.len().saturating_sub(PARTICLE_LIMIT[quality]);
        if self.particles.is_empty() && jets.is_empty() {
            return;
        }
        // Local +Z faces the camera. Derive both yaw and pitch for the overhead view.
        let delta = Vec3::from_array(camera.eye) - Vec3::from_array(camera.target);
        let yaw = delta.x.atan2(delta.z) / 2.0;
        let pitch = -delta.y.atan2(hypot2(delta.x, delta.z)) / 2.0;
        let a = yaw.sin();
        let b = yaw.cos();
        let c = pitch.sin();
        let d = pitch.cos();
        let facing = [b * c, a * d, -a * c, b * d];
        for (slot, (boost_pose, footprint)) in jets.iter().enumerate() {
            let [x, y, z] = [boost_pose[0], boost_pose[1], boost_pose[2]];
            let fx = boost_pose[35];
            let fy = boost_pose[36];
            let fz = boost_pose[37];
            let rear = footprint[1] * 0.5 + footprint[2];
            // Two short exhaust trails anchored to the interpolated rear bumper.
            for side in [-1.0, 1.0] {
                let offset = side * footprint[0] * 0.32;
                for i in 0..6 {
                    let t = i as f32 / 6.0;
                    let pulse = (self.tick * 0.6 + side).sin();
                    let length = rear + 0.08 + t * (1.8 + 0.15 * pulse);
                    let scale = 1.15 - t * 0.62;
                    out.push(entity(
                        format!("jet{slot}:{side}:{i}"),
                        "plume",
                        [
                            x - fx * length - fz * offset,
                            y - fy * length - 0.04,
                            z - fz * length + fx * offset,
                        ],
                        facing,
                        [scale, scale, scale],
                        [0.68 * (1.0 - t).powi(4), 0.98 - 0.6 * t, 1.0, 1.0 - t],
                    ));
                }
            }
        }
        for particle in self.particles.iter().skip(particle_skip) {
            let age = self.tick - particle.born;
            let t = age / 60.0;
            let u = age / particle.life;
            let clod = particle.vy.is_some();
            let rise = if let Some(vy) = particle.vy {
                t * (vy - 4.905 * t)
            } else {
                0.19 + 0.48 * particle.radius * u
            };
            let scale = particle.radius * if clod { 1.0 } else { 0.43 + u };
            let x = particle.x + particle.vx * t;
            let y = particle.y + rise;
            let z = particle.z + particle.vz * t;
            if !crate::shadows::visible(camera, aspect, [x, y, z], scale) {
                continue;
            }
            let alpha = if clod {
                1.0
            } else {
                particle.opacity * (1.0 - u).powf(1.6)
            };
            let roll = particle.roll + t * 0.65;
            let sn = roll.sin();
            let cs = roll.cos();
            let rotation = if clod {
                [(t * 7.0).sin(), 0.0, 0.0, (t * 7.0).cos()]
            } else {
                [
                    b * c * cs + a * d * sn,
                    a * d * cs - b * c * sn,
                    b * d * sn - a * c * cs,
                    b * d * cs + a * c * sn,
                ]
            };
            out.push(entity(
                particle.id.clone(),
                if clod { "earth" } else { "plume" },
                [x, y, z],
                rotation,
                [scale, scale, scale],
                [particle.tint[0], particle.tint[1], particle.tint[2], alpha],
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asset(entity: &Entity) -> &str {
        entity.asset.as_deref().unwrap_or("")
    }

    fn camera(eye: [f32; 3], target: [f32; 3], fov: f32, ortho: f32) -> Camera {
        Camera {
            eye,
            target,
            fov,
            ortho_height: Some(ortho),
            ortho_min_width: None,
        }
    }

    fn render(fx: &TireEffects, quality: u8) -> Vec<Entity> {
        let mut out = Vec::new();
        fx.append(
            &mut out,
            &camera([0.0, 15.0, 10.0], [0.0, 0.0, 0.0], 60.0, 0.0),
            0.0,
            quality,
            &[],
        );
        out
    }

    fn blank_pose() -> [f32; 41] {
        let mut pose = [0.0; 41];
        pose[37] = -1.0;
        pose
    }

    fn set_hub(pose: &mut [f32; 41], i: usize, x: f32, y: f32, z: f32) {
        let hub = 7 * (i + 1);
        pose[hub] = x;
        pose[hub + 1] = y;
        pose[hub + 2] = z;
    }

    fn slide_frame(tick: f32, speed: f32, slip: f32, load: f32, surface: f32) -> [f32; 36] {
        let mut frame = [0.0; 36];
        frame[7] = speed;
        frame[11] = tick;
        for i in 0..4 {
            frame[15 + i * 6] = slip;
            frame[16 + i * 6] = load;
            frame[17 + i * 6] = surface;
        }
        frame
    }

    fn ids_assets(out: &[Entity]) -> Vec<(String, String)> {
        out.iter()
            .map(|e| (e.id.clone(), asset(e).to_string()))
            .collect()
    }

    #[test]
    fn asphalt_slide_lays_rubber_and_smoke_then_marks_expire() {
        let mut fx = TireEffects::default();
        let mut pose = blank_pose();
        for n in 0..40 {
            let x = n as f32 * 0.4;
            for i in 0..4 {
                set_hub(&mut pose, i, x, 0.3, i as f32);
            }
            let frame = slide_frame(n as f32, 24.0, 0.0, 500.0, 1.0);
            fx.update(&[frame], &[pose], false);
        }
        assert!(render(&fx, 2).is_empty());
        for n in 40..70 {
            let x = n as f32 * 0.4;
            for i in 0..4 {
                set_hub(&mut pose, i, x, 0.3, i as f32);
            }
            let frame = slide_frame(n as f32, 24.0, 6.0, 500.0, 1.0);
            fx.update(&[frame], &[pose], false);
        }
        let shot = render(&fx, 2);
        assert!(shot.iter().filter(|e| asset(e) == "rubber").count() > 5);
        assert!(shot.iter().any(|e| asset(e) == "plume"));
        assert!(shot.iter().all(|e| asset(e) != "earth"));
        let paused = slide_frame(69.0, 24.0, 6.0, 500.0, 1.0);
        fx.update(&[paused], &[pose], false);
        assert_eq!(ids_assets(&render(&fx, 2)), ids_assets(&shot));
        let stopped = slide_frame(129.0, 0.0, 6.0, 500.0, 1.0);
        fx.update(&[stopped], &[pose], false);
        assert!(render(&fx, 2).iter().all(|e| asset(e) == "rubber"));
        let expired = slide_frame(129.0 + 1440.0, 0.0, 0.0, 500.0, 1.0);
        fx.update(&[expired], &[pose], false);
        assert!(render(&fx, 2).is_empty());
    }

    #[test]
    fn mixed_contacts_airborne_teleport_limits_and_reset() {
        let mut fx = TireEffects::default();
        let mut pose = blank_pose();
        let mut player = [0.0; 36];
        let mut bot = [0.0; 36];
        bot[7] = 24.0;
        for i in 0..4 {
            bot[15 + i * 6] = 6.0;
            bot[16 + i * 6] = if i == 3 { 0.0 } else { 500.0 };
            bot[17 + i * 6] = [0.0, 2.0, 1.0, 1.0][i];
            set_hub(&mut pose, i, 0.0, 0.3, i as f32);
        }
        let mut player_pose = blank_pose();
        let mut step = |fx: &mut TireEffects,
                        player: &mut [f32; 36],
                        pose: &mut [f32; 41],
                        player_pose: &mut [f32; 41],
                        x: f32| {
            for i in 0..4 {
                set_hub(pose, i, x, 0.3, i as f32);
            }
            player[11] += 1.0;
            bot[11] = player[11];
            fx.update(&[*player, bot], &[*player_pose, *pose], false);
        };
        for n in 0..30 {
            step(
                &mut fx,
                &mut player,
                &mut pose,
                &mut player_pose,
                n as f32 * 0.4,
            );
        }
        step(&mut fx, &mut player, &mut pose, &mut player_pose, 90.0);
        let shot = render(&fx, 2);
        let marks: Vec<_> = shot.iter().filter(|e| asset(e) == "rubber").collect();
        assert!(!marks.is_empty());
        assert!(marks
            .iter()
            .all(|m| (m.position[2] - 2.0).abs() < 1e-5 && m.scale[2] < 2.0));
        for z in [0.0, 1.0] {
            assert!(fx.particles.iter().any(|p| p.z == z && p.vy.is_some()));
            assert!(fx.particles.iter().any(|p| p.z == z && p.vy.is_none()));
        }
        assert!(fx.particles.iter().all(|p| p.z != 3.0));
        assert!(shot.iter().all(|e| {
            e.position
                .iter()
                .chain(e.rotation.iter())
                .chain(e.scale.iter())
                .chain(e.color.iter())
                .all(|n| n.is_finite())
        }));
        render(&fx, 0);
        for i in 0..800 {
            step(
                &mut fx,
                &mut player,
                &mut pose,
                &mut player_pose,
                i as f32 * 0.4,
            );
        }
        assert!(render(&fx, 0).len() <= 90 + 28);
        fx.reset();
        assert!(render(&fx, 2).is_empty());
    }

    #[test]
    fn off_screen_marks_return_when_the_camera_widens() {
        let mut fx = TireEffects::default();
        fx.tick = 0.0;
        fx.marks = [-8.0, 0.0, 8.0]
            .into_iter()
            .map(|x| Mark {
                id: format!("{x}"),
                born: 0.0,
                opacity: 1.0,
                position: [x, 0.0, 0.0],
                scale: [1.0, 1.0, 1.0],
                rotation: [0.0, 0.0, 0.0, 1.0],
            })
            .collect();
        let top = camera([0.0, 10.0, 1.0], [0.0, 0.0, 0.0], 60.0, 10.0);
        let mut near = Vec::new();
        fx.append(&mut near, &top, 1.0, 2, &[]);
        assert_eq!(
            near.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
            ["0"]
        );
        let mut wide = Vec::new();
        fx.append(&mut wide, &top, 2.0, 2, &[]);
        assert_eq!(wide.len(), 3);
        let chase = camera([0.0, 2.0, 0.0], [1.0, 2.0, 0.0], 60.0, 0.0);
        assert!(crate::shadows::visible(&chase, 1.0, [9.0, 2.0, 0.0], 1.0));
        assert!(!crate::shadows::visible(&chase, 1.0, [9.0, 2.0, 10.0], 1.0));
        assert!(!crate::shadows::visible(&chase, 1.0, [-9.0, 2.0, 0.0], 1.0));
    }

    #[test]
    fn oil_sprays_once_per_wet_wheel_including_the_second_car() {
        let mut fx = TireEffects::default();
        let player = [0.0; 36];
        let mut rival = [0.0; 36];
        rival[7] = 24.0;
        rival[16] = 800.0;
        rival[17] = 4.0;
        let mut pose = blank_pose();
        for i in 0..4 {
            set_hub(&mut pose, i, 0.0, 0.3, 0.0);
        }
        fx.update(&[player, rival], &[blank_pose(), pose], false);
        let first = render(&fx, 2);
        let count = first
            .iter()
            .filter(|e| e.id.starts_with("oil-drop-"))
            .count();
        assert!(count > 2);
        let mut next = player;
        next[11] = 1.0;
        rival[11] = 1.0;
        fx.update(&[next, rival], &[blank_pose(), pose], false);
        assert_eq!(render(&fx, 2).len(), count);
        fx.reset();
        assert!(render(&fx, 2).is_empty());
    }

    #[test]
    fn rubber_quad_follows_travel_and_plumes_face_the_camera() {
        let mut fx = TireEffects::default();
        let mut pose = blank_pose();
        pose[35] = 1.0;
        pose[37] = 0.0;
        for n in 0..8 {
            let z = 0.0;
            let x = n as f32 * 0.8;
            for i in 0..4 {
                set_hub(&mut pose, i, x, 0.3, z);
            }
            let mut frame = slide_frame(n as f32, 24.0, 6.0, 500.0, 1.0);
            frame[7] = 24.0;
            frame[9] = 0.0;
            fx.update(&[frame], &[pose], false);
        }
        let shot = render(&fx, 2);
        let mark = shot.iter().find(|e| asset(e) == "rubber").expect("rubber");
        let rotation = mark.rotation;
        let expected = Quat::from_rotation_y(std::f32::consts::FRAC_PI_2).to_array();
        for i in 0..4 {
            assert!((rotation[i] - expected[i]).abs() < 2e-4);
        }
        let local_z = Quat::from_array(rotation) * Vec3::Z;
        assert!(local_z.x > 0.9);

        let mut jets_out = Vec::new();
        let mut boost = blank_pose();
        boost[35] = 0.0;
        boost[36] = 0.0;
        boost[37] = -1.0;
        fx.append(
            &mut jets_out,
            &camera([0.0, 0.0, 10.0], [0.0, 0.0, 0.0], 60.0, 0.0),
            1.6,
            2,
            &[(boost, [1.87, 4.1, 0.0, 0.31])],
        );
        let jet = jets_out
            .iter()
            .find(|e| e.id.starts_with("jet0:"))
            .expect("jet");
        let facing = Quat::from_xyzw(
            jet.rotation[0],
            jet.rotation[1],
            jet.rotation[2],
            jet.rotation[3],
        );
        assert!((facing * Vec3::Z).z > 0.9);
        assert!(jet.position[2] > 0.0);
    }

    #[test]
    fn kitchen_flour_tints_sand_plumes() {
        let mut fx = TireEffects::default();
        let mut pose = blank_pose();
        for n in 0..24 {
            for i in 0..4 {
                set_hub(&mut pose, i, n as f32 * 0.4, 0.3, 0.0);
            }
            let frame = slide_frame(n as f32, 24.0, 0.0, 500.0, 2.0);
            fx.update(&[frame], &[pose], true);
        }
        assert!(fx
            .particles
            .iter()
            .any(|p| p.vy.is_none() && p.tint == [1.0, 0.96, 0.83]));
        assert!(fx
            .particles
            .iter()
            .any(|p| p.vy.is_some() && p.tint == [1.0, 0.96, 0.83]));
    }
}
