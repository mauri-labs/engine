//! Headless physics. Simulation can be disabled for scene schema consumers.
pub use engine_foundation::V3;
pub use engine_time::DT;
use glam::Vec3;
use serde::{Deserialize, Serialize};
mod collider;
pub use collider::{ColliderGeometry, ColliderPart};
#[cfg(feature = "simulation")]
mod backend;
#[cfg(feature = "simulation")]
pub mod collision;
#[cfg(feature = "simulation")]
pub use backend::{BoneChain, BoneLink, Checkpoint, Constraint, DynamicBodyState, FixedScene, Hinge, Mass, Physics};

pub struct BodyInput<'a> {
    pub id: &'a str,
    pub body: &'a Body,
    pub position: V3,
    pub rotation: [f32; 4],
    pub scale: V3,
    pub sphere: bool,
}
#[derive(Clone, Copy, Serialize, Deserialize, Debug, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum BodyKind {
    Fixed,
    Kinematic,
    Dynamic,
}
/// Motion limits in world metres and degrees. Author on a kinematic character.
#[derive(Clone, Copy, Serialize, Deserialize, Debug)]
#[serde(default, deny_unknown_fields)]
pub struct CharacterSettings {
    pub step_height: f32,
    pub step_width: f32,
    pub max_slope_degrees: f32,
    pub snap_distance: Option<f32>,
    pub move_with_platform: bool,
}
impl Default for CharacterSettings {
    fn default() -> Self {
        Self {
            step_height: 0.,
            step_width: 0.12,
            max_slope_degrees: 45.,
            snap_distance: None,
            move_with_platform: false,
        }
    }
}
impl CharacterSettings {
    pub fn valid(&self) -> bool {
        self.step_height.is_finite()
            && self.step_height >= 0.
            && self.step_width.is_finite()
            && self.step_width > 0.
            && (0.0..90.0).contains(&self.max_slope_degrees)
            && self.snap_distance.is_none_or(|v| v.is_finite() && v >= 0.)
    }
}

fn all_collision_layers() -> u32 {
    u32::MAX
}
fn all_layers_enabled(layers: &u32) -> bool {
    *layers == u32::MAX
}

#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct Body {
    /// Membership and accepted memberships, shared by all collider parts.
    #[serde(
        default = "all_collision_layers",
        skip_serializing_if = "all_layers_enabled"
    )]
    pub collision_layers: u32,
    #[serde(
        default = "all_collision_layers",
        skip_serializing_if = "all_layers_enabled"
    )]
    pub collision_mask: u32,
    pub kind: BodyKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub character: Option<CharacterSettings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub colliders: Option<Vec<crate::ColliderPart>>,
    #[serde(default)]
    pub sensor: bool,
    #[serde(default)]
    pub restitution: f32,
    #[serde(default)]
    pub friction: f32,
    #[serde(default)]
    pub velocity: V3,
    #[serde(default)]
    pub lock_rotation: bool,
    #[serde(default)]
    pub ccd: bool,
}
impl Body {
    pub fn allows_collider(&self, part: &ColliderPart) -> bool {
        self.kind != BodyKind::Dynamic || part.supports_dynamic()
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Contact {
    pub a: String,
    pub b: String,
    pub started: bool,
}
impl Contact {
    pub fn other<'a>(&'a self, id: &str) -> Option<&'a str> {
        if self.a == id {
            Some(&self.b)
        } else if self.b == id {
            Some(&self.a)
        } else {
            None
        }
    }
}
#[derive(Clone, Copy, Debug, Serialize)]
pub struct CharacterMotion {
    pub translation: V3,
    /// Swept world-space displacement contributed by a moving support.
    pub support_translation: V3,
    pub grounded: bool,
    pub hits: usize,
}

impl CharacterMotion {
    /// Displacement of the character relative to the surface carrying it.
    pub fn relative_translation(&self) -> V3 {
        (Vec3::from(self.translation) - Vec3::from(self.support_translation)).into()
    }
}

/// A translational sweep hit. Distance, obstacle contact point and outward normal are in world space.

#[derive(Clone, Copy, Debug)]
pub struct ShapeHit<'a> {
    pub entity: &'a str,
    pub distance: f32,
    pub point: V3,
    pub normal: V3,
}

/// Collision groups, inclusion of triggers and optional ignored entity for scene queries.

#[derive(Clone, Copy, Debug)]
pub struct RayFilter<'a> {
    pub layers: u32,
    pub mask: u32,
    pub include_sensors: bool,
    pub exclude: Option<&'a str>,
}

impl Default for RayFilter<'_> {
    fn default() -> Self {
        Self {
            layers: u32::MAX,
            mask: u32::MAX,
            include_sensors: false,
            exclude: None,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PhysicsDebugSnapshot {
    pub colliders: Vec<DebugCollider>,
    pub contacts: Vec<DebugContact>,
    pub sweeps: Vec<DebugSweep>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DebugCollider {
    pub entity: String,
    /// Zero-based child within the runtime collider.
    pub part: usize,
    pub body: BodyKind,
    pub collision_layers: u32,
    pub collision_mask: u32,
    pub sensor: bool,
    pub position: V3,
    /// World quaternion in XYZW order.
    pub rotation: [f32; 4],
    #[serde(flatten)]
    pub geometry: ColliderGeometry,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DebugContact {
    pub a: String,
    pub b: String,
    pub sensor: bool,
    /// World-space solver contacts. Sensor overlaps have no solver manifold.
    pub points: Vec<DebugContactPoint>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DebugContactPoint {
    pub position: V3,
    /// World normal directed from a to b.
    pub normal: V3,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DebugSweep {
    /// Kinematic character.
    pub a: String,
    /// Obstacle hit by the controller.
    pub b: String,
    /// World witness and outward normal on the obstacle.
    pub point: V3,
    pub normal: V3,
}
pub mod carry;
