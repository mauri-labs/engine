mod rolling;
mod hinge;
pub use hinge::Hinge;
mod bone_chain;
pub use bone_chain::{BoneChain, BoneLink};
mod debug;
mod translation;
use crate::{BodyInput, BodyKind, Contact, V3};
use rapier3d::prelude::*;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

/// World-space dynamic body state at a fixed-tick boundary. Rotation uses XYZW order.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct DynamicBodyState {
    pub position: V3,
    pub rotation: [f32; 4],
    pub linear_velocity: V3,
    /// Angular velocity in radians per second, around world-space axes.
    pub angular_velocity: V3,
}

// A vertical sweep cannot land outside its horizontal footprint. Reject
// near misses before Rapier chooses the nearest hit, otherwise a just-cleared
// tread edge can mask the lower step during descent.
fn vertical_candidates(
    shape: &dyn rapier3d::parry::shape::Shape,
    at: &Isometry<f32>,
) -> impl Fn(ColliderHandle, &Collider) -> bool {
    let footprint = shape.compute_aabb(at);
    move |_, other| {
        let bounds = other.compute_aabb();
        footprint.maxs.x >= bounds.mins.x
            && footprint.mins.x <= bounds.maxs.x
            && footprint.maxs.z >= bounds.mins.z
            && footprint.mins.z <= bounds.maxs.z
    }
}

impl Physics {
    fn dynamic_body_handle(&self, id: &str) -> Result<RigidBodyHandle, String> {
        Some(self)
            .and_then(|physics| {
                let handle = *physics.by_name.get(id)?;
                physics.bodies[handle].is_dynamic().then_some(handle)
            })
            .ok_or_else(|| format!("expected dynamic body: {id}"))
    }

    pub fn dynamic_body_state(&self, id: &str) -> Result<DynamicBodyState, String> {
        let handle = self.dynamic_body_handle(id)?;
        let body = &self.bodies[handle];
        let q = body.rotation().quaternion();
        Ok(DynamicBodyState {
            position: (*body.translation()).into(),
            rotation: [q.i, q.j, q.k, q.w],
            linear_velocity: (*body.linvel()).into(),
            angular_velocity: (*body.angvel()).into(),
        })
    }

    /// Teleport a dynamic body and resume both velocities. Invalid input leaves it untouched.
    pub fn restore_dynamic_body(
        &mut self,
        id: &str,
        state: DynamicBodyState,
    ) -> Result<(), String> {
        let handle = self.dynamic_body_handle(id)?;
        if !state
            .position
            .iter()
            .chain(&state.linear_velocity)
            .chain(&state.angular_velocity)
            .all(|v| v.is_finite())
        {
            return Err(format!("non-finite dynamic body state: {id}"));
        }
        if !state.rotation.iter().all(|v| v.is_finite())
            || (glam::Quat::from_array(state.rotation).length_squared() - 1.).abs() > 0.002
        {
            return Err(format!("invalid dynamic body rotation: {id}"));
        }
        self.rotate_to(id, state.rotation);
        self.move_to(id, state.position);
        let body = &mut self.bodies[handle];
        body.set_linvel(state.linear_velocity.into(), true);
        body.set_angvel(state.angular_velocity.into(), true);
        Ok(())
    }
}

fn checked_ray(origin: V3, direction: V3, max: f32) -> Option<Ray> {
    if !max.is_finite() || max < 0. || !origin.iter().all(|v| v.is_finite()) {
        return None;
    }
    Some(Ray::new(origin.into(), unit_direction(direction)?))
}

#[derive(Default)]
struct Queue(Mutex<Vec<CollisionEvent>>);
impl EventHandler for Queue {
    fn handle_collision_event(
        &self,
        _: &RigidBodySet,
        _: &ColliderSet,
        event: CollisionEvent,
        _: Option<&ContactPair>,
    ) {
        self.0.lock().unwrap().push(event)
    }
    fn handle_contact_force_event(
        &self,
        _: f32,
        _: &RigidBodySet,
        _: &ColliderSet,
        _: &ContactPair,
        _: f32,
    ) {
    }
}

// Rescale before normalizing: the squared norm of a finite, large direction can overflow.
fn unit_direction(direction: V3) -> Option<Vector<f32>> {
    let v = Vector::from(direction);
    let largest = v.amax();
    if !largest.is_finite() || largest == 0. {
        return None;
    }
    let scaled = v / largest;
    let length = scaled.norm();
    (largest > 0.00001 / length).then(|| scaled / length)
}

fn collision_groups(layers: u32, mask: u32) -> InteractionGroups {
    InteractionGroups::new(
        Group::from_bits_retain(layers),
        Group::from_bits_retain(mask),
    )
}

pub(crate) fn local_shape(part: &crate::ColliderPart) -> Option<(Isometry<f32>, SharedShape)> {
    use crate::ColliderGeometry::*;
    if !part.is_valid() {
        return None;
    }
    let [x, y, z, w] = part.rotation;
    let rot = Rotation::from_quaternion(rapier3d::na::Quaternion::new(w, x, y, z));
    let pose = Isometry::from_parts(part.position.into(), rot);
    let shape = match &part.geometry {
        Box { size: [x, y, z] } => SharedShape::cuboid(x * 0.5, y * 0.5, z * 0.5),
        Sphere { radius } => SharedShape::ball(*radius),
        Capsule { radius, height } => {
            let half_segment = height * 0.5 - radius;
            if half_segment > 0. {
                SharedShape::capsule_y(half_segment, *radius)
            } else {
                SharedShape::ball(*radius)
            }
        }
        ConvexHull { vertices } => {
            let points: Vec<Point<Real>> = vertices.iter().copied().map(Point::from).collect();
            SharedShape::convex_hull(&points)?
        }
        TriangleMesh {
            vertices,
            triangles,
        } => {
            let points: Vec<Point<Real>> = vertices.iter().copied().map(Point::from).collect();
            SharedShape::trimesh(points, triangles.clone())
        }
    };
    Some((pose, shape))
}

/// A grounded rider follows a point expressed in the supporting collider's frame.
#[derive(Clone)]
struct Support {
    collider: ColliderHandle,
    local: Point<Real>,
    world: Point<Real>,
}

/// In-memory checkpoint of one simulation at a fixed-step boundary.
/// Opaque handles stay private. Use body states for network transport.
pub struct Checkpoint(Box<Physics>);

impl Checkpoint {
    /// Move the captured solver into an independent branch.
    pub fn into_physics(self) -> Physics {
        *self.0
    }
}

/// Identity of fixed collider geometry. Checkpoints share this token until
/// a fixed transform or topology changes. Identity cannot alias a new world.
#[derive(Clone, Debug, Default)]
pub struct FixedScene(Arc<()>);

impl PartialEq for FixedScene {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for FixedScene {}

pub struct Physics {
    fixed_scene: FixedScene,
    moving_layers: u32,
    pipeline: PhysicsPipeline,
    islands: IslandManager,
    broad: BroadPhaseMultiSap,
    narrow: NarrowPhase,
    bodies: RigidBodySet,
    colliders: ColliderSet,
    impulse: ImpulseJointSet,
    multibody: MultibodyJointSet,
    ccd: CCDSolver,
    query: QueryPipeline,
    query_dirty: bool,
    // Newly spawned colliders are absent from the bounds index until its next sync.
    unindexed: Vec<ColliderHandle>,
    events: Queue,
    // Copy-on-write: checkpoints share these maps until a topology change.
    by_name: Arc<HashMap<String, RigidBodyHandle>>,
    names: Arc<HashMap<ColliderHandle, String>>,
    gravity: Vector<f32>,
    supports: HashMap<RigidBodyHandle, Support>,
}
impl Physics {
    /// A mask ever used for dynamic or kinematic collision geometry remains
    /// conservatively ineligible, even after removing the moving collider.
    pub fn fixed_scene(&self, mask: u32) -> Option<&FixedScene> {
        (self.moving_layers & mask == 0).then_some(&self.fixed_scene)
    }

    pub fn checkpoint(&self) -> Checkpoint {
        Checkpoint(Box::new(Self {
            fixed_scene: self.fixed_scene.clone(),
            moving_layers: self.moving_layers,
            pipeline: PhysicsPipeline::new(),
            events: Queue::default(),
            islands: self.islands.clone(),
            broad: self.broad.clone(),
            narrow: self.narrow.clone(),
            bodies: self.bodies.clone(),
            colliders: self.colliders.clone(),
            impulse: self.impulse.clone(),
            multibody: self.multibody.clone(),
            ccd: self.ccd.clone(),
            query: self.query.clone(),
            query_dirty: self.query_dirty,
            unindexed: self.unindexed.clone(),
            by_name: Arc::clone(&self.by_name),
            names: Arc::clone(&self.names),
            gravity: self.gravity,
            supports: self.supports.clone(),
        }))
    }
    /// Replace the complete scene. Discard handles acquired after capture.
    pub fn restore(&mut self, checkpoint: Checkpoint) {
        *self = checkpoint.into_physics();
    }
    pub fn new(g: V3) -> Self {
        Self {
            fixed_scene: FixedScene::default(),
            moving_layers: 0,
            pipeline: PhysicsPipeline::new(),
            islands: IslandManager::new(),
            broad: BroadPhaseMultiSap::new(),
            narrow: NarrowPhase::new(),
            bodies: RigidBodySet::new(),
            colliders: ColliderSet::new(),
            impulse: ImpulseJointSet::new(),
            multibody: MultibodyJointSet::new(),
            ccd: CCDSolver::new(),
            query: QueryPipeline::new(),
            query_dirty: true,
            unindexed: Vec::new(),
            events: Queue::default(),
            by_name: Arc::default(),
            names: Arc::default(),
            gravity: g.into(),
            supports: HashMap::new(),
        }
    }
    pub fn prune_removed_colliders(&mut self) {
        self.unindexed.retain(|h| self.colliders.contains(*h));
        self.supports
            .retain(|_, s| self.colliders.contains(s.collider));
    }
    pub fn contains_body(&self, id: &str) -> bool {
        self.by_name.contains_key(id)
    }
    pub fn add(&mut self, e: BodyInput) -> Result<(), String> {
        let def = e.body;
        if self.contains_body(e.id)
            || !e
                .position
                .iter()
                .chain(&e.rotation)
                .chain(&def.velocity)
                .all(|x| x.is_finite())
            || (glam::Quat::from_array(e.rotation).length_squared() - 1.).abs() > 0.002
            || def
                .colliders
                .as_ref()
                .is_some_and(|parts| parts.is_empty() || parts.iter().any(|p| !p.is_valid()))
            || (def.colliders.is_none() && !e.scale.iter().all(|v| v.is_finite() && *v > 0.))
            || ![def.friction, def.restitution]
                .iter()
                .all(|x| x.is_finite() && *x >= 0.)
        {
            return Err(format!("Invalid or duplicate body: {}", e.id));
        }
        if def
            .colliders
            .as_ref()
            .is_some_and(|parts| parts.iter().any(|p| !def.allows_collider(p)))
        {
            return Err(format!(
                "Dynamic body cannot use triangle mesh collider: {}",
                e.id
            ));
        }
        let collider = match def.colliders.as_deref() {
            Some([part]) => {
                let (pose, shape) = local_shape(part)
                    .ok_or_else(|| format!("Invalid collider geometry: {}", e.id))?;
                ColliderBuilder::new(shape).position(pose)
            }
            Some(parts) => {
                let shapes = parts
                    .iter()
                    .map(local_shape)
                    .collect::<Option<Vec<_>>>()
                    .ok_or_else(|| format!("Invalid collider geometry: {}", e.id))?;
                ColliderBuilder::compound(shapes)
            }
            None => match e.sphere {
                true => ColliderBuilder::ball(e.scale[0] * 0.5),
                _ => ColliderBuilder::cuboid(e.scale[0] * 0.5, e.scale[1] * 0.5, e.scale[2] * 0.5),
            },
        };
        if matches!(def.kind, BodyKind::Fixed) {
            Arc::make_mut(&mut self.fixed_scene.0);
        } else {
            self.moving_layers |= def.collision_layers;
        }
        self.query_dirty = true;
        let q = e.rotation;
        let rot = Rotation::from_quaternion(rapier3d::na::Quaternion::new(q[3], q[0], q[1], q[2]));
        let builder = match def.kind {
            BodyKind::Fixed => RigidBodyBuilder::fixed(),
            BodyKind::Kinematic => RigidBodyBuilder::kinematic_position_based(),
            BodyKind::Dynamic => RigidBodyBuilder::dynamic(),
        };
        let mut builder = builder
            .position(Isometry::from_parts(e.position.into(), rot))
            .linvel(def.velocity.into())
            .ccd_enabled(def.ccd);
        if def.lock_rotation {
            builder = builder.lock_rotations()
        }
        let h = self.bodies.insert(builder.build());
        let collider = collider
            .collision_groups(collision_groups(def.collision_layers, def.collision_mask))
            .sensor(def.sensor)
            .friction(def.friction)
            .restitution(def.restitution)
            .restitution_combine_rule(CoefficientCombineRule::Max)
            .active_events(ActiveEvents::COLLISION_EVENTS)
            .active_collision_types(ActiveCollisionTypes::all())
            .build();
        let c = self
            .colliders
            .insert_with_parent(collider, h, &mut self.bodies);
        self.unindexed.push(c);
        Arc::make_mut(&mut self.names).insert(c, e.id.to_owned());
        Arc::make_mut(&mut self.by_name).insert(e.id.to_owned(), h);
        Ok(())
    }
    pub fn remove(&mut self, id: &str) {
        // A missing id must not detach maps shared with a checkpoint.
        if !self.by_name.contains_key(id) {
            return;
        }
        if let Some(h) = Arc::make_mut(&mut self.by_name).remove(id) {
            self.query_dirty = true;
            if self.bodies[h].is_fixed() {
                Arc::make_mut(&mut self.fixed_scene.0);
            }
            self.supports.remove(&h);
            let names = Arc::make_mut(&mut self.names);
            for c in self.bodies[h].colliders() {
                names.remove(c);
            }
            self.bodies.remove(
                h,
                &mut self.islands,
                &mut self.colliders,
                &mut self.impulse,
                &mut self.multibody,
                true,
            );
        }
    }
    pub fn counts(&self) -> (usize, usize) {
        (self.bodies.len(), self.colliders.len())
    }
    pub fn rotate_to(&mut self, id: &str, q: [f32; 4]) {
        if !q.iter().all(|v| v.is_finite())
            || (glam::Quat::from_array(q).length_squared() - 1.).abs() > 0.002
        {
            return;
        }
        if let Some(h) = self.by_name.get(id) {
            let b = &mut self.bodies[*h];
            let r =
                Rotation::from_quaternion(rapier3d::na::Quaternion::new(q[3], q[0], q[1], q[2]));
            self.query_dirty = true;
            if b.is_fixed() {
                Arc::make_mut(&mut self.fixed_scene.0);
            }
            b.set_rotation(r, true);
            if b.is_kinematic() {
                b.set_next_kinematic_rotation(r)
            }
        }
    }
    pub fn move_to(&mut self, id: &str, p: V3) {
        if !p.iter().all(|v| v.is_finite()) {
            return;
        }
        if let Some(h) = self.by_name.get(id) {
            let b = &mut self.bodies[*h];
            self.query_dirty = true;
            if b.is_fixed() {
                Arc::make_mut(&mut self.fixed_scene.0);
            }
            b.set_translation(p.into(), true);
            if b.is_kinematic() {
                b.set_next_kinematic_translation(p.into())
            }
        }
    }
    pub fn velocity(&self, id: &str) -> Option<V3> {
        self.by_name
            .get(id)
            .map(|h| (*self.bodies[*h].linvel()).into())
    }
    pub fn set_velocity(&mut self, id: &str, v: V3) {
        if !v.iter().all(|v| v.is_finite()) {
            return;
        }
        if let Some(h) = self.by_name.get(id) {
            self.bodies[*h].set_linvel(v.into(), true)
        }
    }
    pub fn navigation_bounds(&self, ids: &[&str]) -> Result<Vec<([f32; 3], [f32; 3])>, String> {
        let mut bounds = Vec::new();
        for &id in ids {
            let handle = self
                .by_name
                .get(id)
                .ok_or_else(|| format!("Missing navigation body: {id}"))?;
            for &part in self.bodies[*handle].colliders() {
                let collider = &self.colliders[part];
                if collider.is_sensor() || !collider.is_enabled() {
                    continue;
                }
                // Read the body directly, including moves before the next physics step.
                let pose =
                    self.bodies[*handle].position() * collider.position_wrt_parent().unwrap();
                if let Some(compound) = collider.shape().as_compound() {
                    for (local, shape) in compound.shapes() {
                        let aabb = shape.compute_aabb(&(pose * local));
                        bounds.push((aabb.mins.into(), aabb.maxs.into()));
                    }
                } else {
                    let aabb = collider.shape().compute_aabb(&pose);
                    bounds.push((aabb.mins.into(), aabb.maxs.into()));
                }
            }
        }
        Ok(bounds)
    }

    fn refresh_query(&mut self) {
        if self.query_dirty {
            self.bodies
                .propagate_modified_body_positions_to_colliders(&mut self.colliders);
            self.query.update(&self.colliders);
            self.query_dirty = false;
            self.unindexed.clear();
        }
    }
    /// Kinematic decks and dynamic platforms may retain/apply `move_with_platform`
    /// carry. Sensors never qualify; other character controllers (bodies that
    /// currently track a support point) are not platforms either.
    fn platform_carries_riders(&self, collider: &Collider) -> bool {
        if collider.is_sensor() {
            return false;
        }
        let Some(parent) = collider.parent() else {
            return false;
        };
        if self.supports.contains_key(&parent) {
            return false;
        }
        let body = &self.bodies[parent];
        body.is_kinematic() || body.is_dynamic()
    }

    /// Check the actual walkable support before accepting a jump edge. A floor
    /// may have moved away or been removed since the previous simulation tick.
    pub fn character_on_floor(&mut self, id: &str, slope_degrees: f32) -> Option<bool> {
        let handle = *self.by_name.get(id)?;
        self.refresh_query();
        let body = &self.bodies[handle];
        let collider = &self.colliders[*body.colliders().first()?];
        let controller = rapier3d::control::KinematicCharacterController::default();
        let height = collider.shape().compute_local_aabb().extents().y;
        let margin = match controller.offset {
            rapier3d::control::CharacterLength::Relative(f) => height * f,
            rapier3d::control::CharacterLength::Absolute(d) => d,
        };
        let mut options = rapier3d::parry::query::ShapeCastOptions::with_max_time_of_impact(
            margin * 1.1 + 0.0001,
        );
        options.compute_impact_geometry_on_penetration = true;
        let overlaps = vertical_candidates(collider.shape(), collider.position());
        Some(
            self.query
                .cast_shape(
                    &self.bodies,
                    &self.colliders,
                    collider.position(),
                    &-Vector::y(),
                    collider.shape(),
                    options,
                    QueryFilter::default()
                        .groups(collider.collision_groups())
                        .exclude_rigid_body(handle)
                        .exclude_sensors()
                        .predicate(&overlaps),
                )
                .is_some_and(|(_, hit)| hit.normal1.y + 0.0001 >= slope_degrees.to_radians().cos()),
        )
    }
    pub fn character_motion(
        &mut self,
        id: &str,
        delta: V3,
        settings: Option<&crate::CharacterSettings>,
        push_mass: f32,
        mut debug_sweeps: Option<&mut Vec<crate::DebugSweep>>,
    ) -> Option<(crate::CharacterMotion, bool)> {
        let handle = *self.by_name.get(id)?;
        self.refresh_query();
        let body = &self.bodies[handle];
        if !body.is_kinematic() {
            return None;
        }
        let collider = &self.colliders[*body.colliders().first()?];
        use rapier3d::control::{CharacterAutostep, CharacterLength, KinematicCharacterController};
        let mut controller = KinematicCharacterController::default();
        if let Some(settings) = settings {
            let slope = settings.max_slope_degrees.to_radians();
            controller.max_slope_climb_angle = slope;
            controller.min_slope_slide_angle = slope;
            if settings.step_height > 0. {
                controller.autostep = Some(CharacterAutostep {
                    max_height: CharacterLength::Absolute(settings.step_height),
                    min_width: CharacterLength::Absolute(settings.step_width),
                    include_dynamic_bodies: false,
                });
            }
            if let Some(distance) = settings.snap_distance {
                controller.snap_to_ground =
                    (distance > 0.).then_some(CharacterLength::Absolute(distance));
            }
        }
        let filter = QueryFilter::default()
            .groups(collider.collision_groups())
            .exclude_rigid_body(handle)
            .exclude_sensors();
        let mut hits = 0;
        let mut on_hit = |collision: rapier3d::control::CharacterCollision| {
            hits += 1;
            if let Some(sweeps) = debug_sweeps.as_deref_mut() {
                sweeps.push(crate::DebugSweep {
                    a: id.to_owned(),
                    b: self.names[&collision.handle].clone(),
                    point: collision.hit.witness1.coords.into(),
                    normal: (*collision.hit.normal1).into(),
                });
            }
        };
        let mut pose = *collider.position();
        let follows = settings.is_some_and(|s| s.move_with_platform);
        let mut carry = Vector::zeros();
        let mut retained_ground = false;
        if let Some(support) = self.supports.remove(&handle) {
            // External corrections and teleports invalidate the previous point of support.
            let stayed = *body.translation() == support.world.coords;
            if let Some(deck) = self.colliders.get(support.collider).filter(|_| stayed) {
                let desired = deck.position() * support.local - support.world;
                retained_ground = desired.norm_squared() < 1.0e-10;
                if follows && !retained_ground && self.platform_carries_riders(deck) {
                    // The deck has already moved. Sweep its rider against the rest of the
                    // world before testing the rider's own input against the new deck pose.
                    carry = controller
                        .move_shape(
                            crate::DT,
                            &self.bodies,
                            &self.colliders,
                            &self.query,
                            collider.shape(),
                            &pose,
                            desired,
                            filter.exclude_collider(support.collider),
                            &mut on_hit,
                        )
                        .translation;
                    pose.translation.vector += carry;
                }
            }
        }
        // Rapier can interpret the tangent of horizontal input as uphill intent. For
        // walking, confirm the walkable face under an oblique hit and preserve motion
        // along the contour. Probing the face distinguishes ramps from step corners.
        let mut incline = None;
        let mut push_contacts = Vec::new();
        let mut ceiling = false;
        let mut result = controller.move_shape(
            crate::DT,
            &self.bodies,
            &self.colliders,
            &self.query,
            collider.shape(),
            &pose,
            delta.into(),
            filter,
            |collision| {
                on_hit(collision);
                ceiling |= delta[1] > 0. && collision.hit.normal1.y < -0.01;
                if push_mass > 0.
                    && self.colliders[collision.handle]
                        .parent()
                        .is_some_and(|h| self.bodies[h].is_dynamic())
                {
                    push_contacts.push(collision);
                }
                if settings.is_none() || delta[1] > 0. || incline.is_some() {
                    return;
                }
                let normal = collision.hit.normal1;
                let limit = controller.max_slope_climb_angle.cos();
                if normal.y <= 0.001 || normal.y + 0.0001 >= limit {
                    return;
                }
                let solid = &self.colliders[collision.handle];
                let ray = Ray::new(collision.hit.witness1 + Vector::y() * 0.01, -Vector::y());
                if let Some(face) =
                    solid
                        .shape()
                        .cast_ray_and_get_normal(solid.position(), &ray, 0.02, false)
                {
                    if face.normal.y > 0.001 && face.normal.y + 0.0001 < limit {
                        let horizontal = Vector::new(face.normal.x, 0., face.normal.z).normalize();
                        if collision.translation_remaining.dot(&horizontal) < 0. {
                            incline = Some((collision, horizontal));
                        }
                    }
                }
            },
        );
        if let Some((hit, outward)) = incline.filter(|_| result.translation.y > 0.0001) {
            let remaining = hit.translation_remaining;
            let along_face = remaining - outward * remaining.dot(&outward).min(0.);
            result = controller.move_shape(
                crate::DT,
                &self.bodies,
                &self.colliders,
                &self.query,
                collider.shape(),
                &hit.character_pos,
                along_face,
                filter,
                &mut on_hit,
            );
            result.translation += hit.translation_applied;
        }
        // Rapier snaps only if its resolved motion has a downward component.
        // A box sliding horizontally off a tread can have exactly zero vertical
        // motion at the edge. Check both endpoints with the same separation margin.
        if let Some(distance) = settings.and_then(|s| s.snap_distance).filter(|d| *d > 0.) {
            if delta[1] <= 0. {
                let height = collider.shape().compute_local_aabb().extents().y;
                let offset = match controller.offset {
                    CharacterLength::Relative(fraction) => fraction * height,
                    CharacterLength::Absolute(length) => length,
                };
                let floor_distance = |at: &Isometry<f32>, max| {
                    let options = rapier3d::parry::query::ShapeCastOptions {
                        target_distance: 0.,
                        max_time_of_impact: max + offset,
                        compute_impact_geometry_on_penetration: true,
                        stop_at_penetration: false,
                    };
                    let overlaps = vertical_candidates(collider.shape(), at);
                    self.query
                        .cast_shape(
                            &self.bodies,
                            &self.colliders,
                            at,
                            &-Vector::y(),
                            collider.shape(),
                            options,
                            filter.predicate(&overlaps),
                        )
                        .filter(|(_, hit)| {
                            hit.normal1.y + 0.0001 >= controller.max_slope_climb_angle.cos()
                        })
                        .map(|(other, hit)| (other, (hit.time_of_impact - offset).max(0.)))
                };
                if retained_ground || floor_distance(&pose, offset * 0.25 + 0.0001).is_some() {
                    let mut end = pose;
                    end.translation.vector += result.translation;
                    if let Some((other, drop)) = floor_distance(&end, distance) {
                        result.translation.y -= drop;
                        result.grounded = true;
                        // On a convex edge adjacent shape casts may disagree on the
                        // normal. Retain this confirmed contact until either pose moves.
                        let world = Point::from(body.translation() + (carry + result.translation));
                        self.supports.insert(
                            handle,
                            Support {
                                collider: other,
                                local: self.colliders[other]
                                    .position()
                                    .inverse_transform_point(&world),
                                world,
                            },
                        );
                    }
                }
            }
        }
        let mut grounded = result.grounded;
        if follows && delta[1] <= 0. {
            pose.translation.vector += result.translation;
            let height = collider.shape().compute_local_aabb().extents().y;
            let offset = match controller.offset {
                CharacterLength::Relative(fraction) => fraction * height,
                CharacterLength::Absolute(length) => length,
            };
            // Probe all solids so a fixed floor between the rider and a moving deck
            // masks the deck. The small probe spans the controller's separation margin.
            let options = rapier3d::parry::query::ShapeCastOptions::with_max_time_of_impact(
                offset * 1.1 + 0.0001,
            );
            let overlaps = vertical_candidates(collider.shape(), &pose);
            if let Some((other, hit)) = self.query.cast_shape(
                &self.bodies,
                &self.colliders,
                &pose,
                &-Vector::y(),
                collider.shape(),
                options,
                filter.predicate(&overlaps),
            ) {
                if hit.normal1.y >= controller.max_slope_climb_angle.cos() {
                    grounded = true;
                    let ground = &self.colliders[other];
                    if self.platform_carries_riders(ground) {
                        // Use the body origin, including for a collider with a local offset.
                        let world = Point::from(body.translation() + (carry + result.translation));
                        self.supports.insert(
                            handle,
                            Support {
                                collider: other,
                                local: ground.position().inverse_transform_point(&world),
                                world,
                            },
                        );
                    }
                }
            }
        }
        if !push_contacts.is_empty() {
            controller.solve_character_collision_impulses(
                crate::DT,
                &mut self.bodies,
                &self.colliders,
                &self.query,
                collider.shape(),
                push_mass,
                &push_contacts,
                filter,
            );
        }
        Some((
            crate::CharacterMotion {
                translation: (carry + result.translation).into(),
                support_translation: carry.into(),
                grounded,
                hits,
            },
            ceiling,
        ))
    }
    /// Physics queries normally sample the latest tick. For a camera, sweep against
    /// the *displayed* obstacle poses, including a door crossing between fixed ticks.
    pub fn camera_clearance<'a>(
        &self,
        movers: impl Iterator<Item = &'a str>,
        sample_pose: impl Fn(&str) -> Option<(V3, [f32; 4])>,
        alpha: f32,
        actor: &str,
        pivot: V3,
        direction: V3,
        length: f32,
        radius: f32,
        layers: u32,
    ) -> f32 {
        use rapier3d::parry::{
            bounding_volume::BoundingVolume,
            query::{cast_shapes, ShapeCastOptions},
        };
        let start = Point::from(pivot);
        let direction = Vector::from(direction);
        let end = start + direction * length;
        let arm_bounds = Aabb::new(start.inf(&end), start.sup(&end)).loosened(radius);
        let probe = Ball::new(radius);
        let probe_pose = Isometry::from_parts(pivot.into(), Rotation::identity());
        let mut nearest = length;
        // Only changed poses can enter the arm between the bounds index's latest
        // snapshot and this displayed frame. Physical bodies are scene roots.
        let sample_movers = alpha < 1. || self.query_dirty;
        let mut sweep = |handle: ColliderHandle, changed: bool| {
            let Some(id) = self.names.get(&handle) else {
                return true;
            };
            let collider = &self.colliders[handle];
            if id == actor
                || collider.is_sensor()
                || collider.collision_groups().memberships.bits() & layers == 0
            {
                return true;
            }
            // Streamed static solids have no presentation entity to interpolate.
            let previous = if sample_movers { sample_pose(id) } else { None };
            if changed != previous.is_some() {
                return true;
            }
            let pose = match previous {
                Some((position, [x, y, z, w])) => {
                    let rotation =
                        Rotation::from_quaternion(rapier3d::na::Quaternion::new(w, x, y, z));
                    let body = Isometry::from_parts(position.into(), rotation);
                    body * collider.position_wrt_parent().unwrap()
                }
                None => *collider.position(),
            };
            if !arm_bounds.intersects(&collider.shape().compute_aabb(&pose)) {
                return true;
            }
            let options = ShapeCastOptions::with_max_time_of_impact(nearest);
            if let Ok(Some(hit)) = cast_shapes(
                &probe_pose,
                &direction,
                &probe,
                &pose,
                &Vector::zeros(),
                collider.shape(),
                options,
            ) {
                nearest = nearest.min(hit.time_of_impact);
            }
            nearest > 0.
        };
        self.query
            .colliders_with_aabb_intersecting_aabb(&arm_bounds, |handle| sweep(*handle, false));
        if !self.unindexed.iter().all(|handle| sweep(*handle, false)) {
            return 0.;
        }
        if sample_movers {
            for id in movers {
                if let Some(body) = self.by_name.get(id) {
                    if !self.bodies[*body]
                        .colliders()
                        .iter()
                        .all(|handle| sweep(*handle, true))
                    {
                        return 0.;
                    }
                }
            }
        }
        nearest
    }
    fn scene_filter(&self, options: crate::RayFilter<'_>) -> QueryFilter<'static> {
        let mut filter =
            QueryFilter::default().groups(collision_groups(options.layers, options.mask));
        if !options.include_sensors {
            filter = filter.exclude_sensors();
        }
        if let Some(handle) = options.exclude.and_then(|id| self.by_name.get(id)) {
            filter = filter.exclude_rigid_body(*handle);
        }
        filter
    }

    pub fn cast_shape(
        &mut self,
        part: &crate::ColliderPart,
        direction: V3,
        range: f32,
        options: crate::RayFilter<'_>,
    ) -> Option<crate::ShapeHit<'_>> {
        if !part.is_valid() || !range.is_finite() || range < 0. {
            return None;
        }
        let direction = unit_direction(direction)?;
        let (pose, shape) = local_shape(part)?;
        self.refresh_query();
        let (handle, hit) = self.query.cast_shape(
            &self.bodies,
            &self.colliders,
            &pose,
            &direction,
            shape.as_ref(),
            rapier3d::parry::query::ShapeCastOptions::with_max_time_of_impact(range),
            self.scene_filter(options),
        )?;
        Some(crate::ShapeHit {
            entity: self.names.get(&handle)?,
            distance: hit.time_of_impact,
            point: hit.witness1.coords.into(),
            normal: (*hit.normal1).into(),
        })
    }

    pub fn overlap_shape(
        &mut self,
        part: &crate::ColliderPart,
        options: crate::RayFilter<'_>,
    ) -> Vec<&str> {
        if !part.is_valid() {
            return Vec::new();
        }
        let Some((pose, shape)) = local_shape(part) else {
            return Vec::new();
        };
        self.refresh_query();
        let mut hits = Vec::new();
        self.query.intersections_with_shape(
            &self.bodies,
            &self.colliders,
            &pose,
            shape.as_ref(),
            self.scene_filter(options),
            |handle| {
                if let Some(id) = self.names.get(&handle) {
                    hits.push(id.as_str());
                }
                true
            },
        );
        hits.sort_unstable();
        hits.dedup();
        hits
    }

    pub fn raycast(
        &mut self,
        origin: V3,
        direction: V3,
        max: f32,
        options: crate::RayFilter<'_>,
    ) -> Option<(&str, f32)> {
        self.refresh_query();
        let ray = checked_ray(origin, direction, max)?;
        let filter = self.scene_filter(options);
        let (h, t) = self
            .query
            .cast_ray(&self.bodies, &self.colliders, &ray, max, true, filter)?;
        Some((self.names.get(&h)?.as_str(), t))
    }

    /// Certify a unique fixed ray result for replay. The outer None requests
    /// the usual nearest-hit query (including ties and end-point hits). Avoid
    /// caching ambiguous intersections whose order could change after BVH refit.
    pub fn unique_fixed_ray(
        &mut self,
        origin: V3,
        direction: V3,
        max: f32,
        mask: u32,
    ) -> Option<Option<(f32, V3)>> {
        self.fixed_scene(mask)?;
        let ray = checked_ray(origin, direction, max)?;
        self.refresh_query();
        let filter = self.scene_filter(crate::RayFilter {
            mask,
            ..Default::default()
        });
        let mut result = None;
        let mut ambiguous = false;
        self.query.intersections_with_ray(
            &self.bodies,
            &self.colliders,
            &ray,
            max,
            true,
            filter,
            |_, hit| {
                if result.is_some() || hit.time_of_impact >= max {
                    ambiguous = true;
                    return false;
                }
                result = Some((hit.time_of_impact, hit.normal.into()));
                true
            },
        );
        (!ambiguous).then_some(result)
    }

    /// Parallel probes with one scene sync, unit direction and collision filter.
    /// Keep the ordinary BVH nearest-hit traversal, including tied surfaces.
    pub fn parallel_rays<const N: usize>(
        &mut self,
        origins: [V3; N],
        direction: V3,
        max: f32,
        options: crate::RayFilter<'_>,
    ) -> [Option<(f32, V3)>; N] {
        self.refresh_query();
        let Some(unit) = unit_direction(direction) else {
            return [None; N];
        };
        if !max.is_finite() || max < 0. {
            return [None; N];
        }
        let filter = self.scene_filter(options);
        origins.map(|origin| {
            if !origin.iter().all(|v| v.is_finite()) {
                return None;
            }
            let ray = Ray::new(origin.into(), unit);
            let (_, hit) = self.query.cast_ray_and_get_normal(
                &self.bodies, &self.colliders, &ray, max, true, filter,
            )?;
            Some((hit.time_of_impact, hit.normal.into()))
        })
    }

    /// Nearest hit, distance in metres and surface normal in world coordinates.
    pub fn raycast_with_normal(
        &mut self,
        origin: V3,
        direction: V3,
        max: f32,
        options: crate::RayFilter<'_>,
    ) -> Option<(&str, f32, V3)> {
        self.refresh_query();
        let ray = checked_ray(origin, direction, max)?;
        let filter = self.scene_filter(options);
        let (h, hit) = self.query.cast_ray_and_get_normal(
            &self.bodies,
            &self.colliders,
            &ray,
            max,
            true,
            filter,
        )?;
        Some((
            self.names.get(&h)?.as_str(),
            hit.time_of_impact,
            hit.normal.into(),
        ))
    }
    pub fn step(&mut self, events: &mut Vec<Contact>) {
        self.pipeline.step(
            &self.gravity,
            &IntegrationParameters {
                dt: crate::DT,
                ..Default::default()
            },
            &mut self.islands,
            &mut self.broad,
            &mut self.narrow,
            &mut self.bodies,
            &mut self.colliders,
            &mut self.impulse,
            &mut self.multibody,
            &mut self.ccd,
            Some(&mut self.query),
            &(),
            &self.events,
        );
        self.query_dirty = false;
        self.unindexed.clear();
        for ev in self.events.0.get_mut().unwrap().drain(..) {
            if let (Some(a), Some(b)) = (
                self.names.get(&ev.collider1()),
                self.names.get(&ev.collider2()),
            ) {
                events.push(Contact {
                    a: a.clone(),
                    b: b.clone(),
                    started: ev.started(),
                });
            }
        }
    }
    pub fn poses(&self) -> impl Iterator<Item = (&str, V3, [f32; 4])> {
        self.by_name.iter().filter_map(|(id, h)| {
            let b = &self.bodies[*h];
            if !b.is_dynamic() {
                return None;
            };
            let q = b.rotation().quaternion();
            Some((id.as_str(), (*b.translation()).into(), [q.i, q.j, q.k, q.w]))
        })
    }
}

/// Total mass in kilograms, or uniform density in kg/m³.
pub enum Mass {
    Kilograms(f32),
    Density(f32),
}

#[derive(Clone, Copy)]
pub struct Constraint(ImpulseJointHandle);

impl Physics {
    pub fn set_mass(&mut self, id: &str, value: Mass) -> Result<(), String> {
        let h = self.dynamic_body_handle(id)?;
        let v = match value {
            Mass::Density(x) | Mass::Kilograms(x) => x,
        };
        if !v.is_finite() || v <= 0. {
            return Err("invalid mass".into());
        }
        let body = &mut self.bodies[h];
        // BodyInput installs exactly one collider, including compound shapes.
        let collider = &mut self.colliders[body.colliders()[0]];
        match value {
            Mass::Density(x) => collider.set_density(x),
            Mass::Kilograms(x) => collider.set_mass(x),
        }
        body.recompute_mass_properties_from_colliders(&self.colliders);
        body.wake_up(true);
        Ok(())
    }
    pub fn impulse(&mut self, id: &str, impulse: V3) -> Result<(), String> {
        let h = self.dynamic_body_handle(id)?;
        if !impulse.iter().all(|x| x.is_finite()) {
            return Err("invalid impulse".into());
        }
        self.bodies[h].apply_impulse(impulse.into(), true);
        Ok(())
    }
    /// Apply an impulse (N·s) at a world-space position (m), including angular response.
    pub fn impulse_at_point(&mut self, id: &str, impulse: V3, point: V3) -> Result<(), String> {
        self.impulses_at_points(id, [(impulse, point)])
    }

    /// Apply ordered (impulse, world point) pairs with a single body lookup.
    /// As with individual calls, an error stops after the preceding impulses.
    pub fn impulses_at_points(
        &mut self,
        id: &str,
        impulses: impl IntoIterator<Item = (V3, V3)>,
    ) -> Result<(), String> {
        let h = self.dynamic_body_handle(id)?;
        let body = &mut self.bodies[h];
        for (impulse, point) in impulses {
            if !impulse.iter().chain(&point).all(|x| x.is_finite()) {
                return Err("invalid impulse".into());
            }
            body.apply_impulse_at_point(impulse.into(), point.into(), true);
        }
        Ok(())
    }
    pub fn is_sleeping(&self, id: &str) -> Result<bool, String> {
        Ok(self.bodies[self.dynamic_body_handle(id)?].is_sleeping())
    }
    pub fn set_sleeping(&mut self, id: &str, sleep: bool) -> Result<(), String> {
        let h = self.dynamic_body_handle(id)?;
        if sleep {
            self.bodies[h].sleep()
        } else {
            self.bodies[h].wake_up(true)
        }
        Ok(())
    }
    /// Lock the current relative transform. The constraint belongs to this simulation.
    pub fn attach(&mut self, parent: &str, child: &str) -> Result<Constraint, String> {
        let a = *self.by_name.get(parent).ok_or("missing parent")?;
        let b = self.dynamic_body_handle(child)?;
        if a == b {
            return Err("self constraint".into());
        }
        let local = self.bodies[a].position().inverse() * self.bodies[b].position();
        let joint = FixedJointBuilder::new()
            .local_frame1(local)
            .contacts_enabled(false);
        Ok(Constraint(self.impulse.insert(a, b, joint, true)))
    }
    pub fn detach(&mut self, c: Constraint) -> bool {
        self.impulse.remove(c.0, true).is_some()
    }
}

#[test]
fn checkpoint_name_sharing() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Physics>();
    assert_send_sync::<Checkpoint>();

    let body = crate::Body {
        kind: BodyKind::Fixed,
        character: None,
        collision_layers: u32::MAX,
        collision_mask: u32::MAX,
        colliders: None,
        sensor: false,
        restitution: 0.,
        friction: 0.5,
        velocity: [0.; 3],
        lock_rotation: false,
        ccd: false,
    };
    let input = |id| BodyInput {
        id,
        body: &body,
        position: [0.; 3],
        rotation: [0., 0., 0., 1.],
        scale: [1.; 3],
        sphere: false,
    };
    let shared = |a: &Physics, b: &Physics| {
        let by_name = Arc::ptr_eq(&a.by_name, &b.by_name);
        assert_eq!(by_name, Arc::ptr_eq(&a.names, &b.names));
        by_name
    };
    let ids = |p: &Physics| {
        let mut bodies: Vec<String> = p.by_name.keys().cloned().collect();
        let mut colliders: Vec<String> = p.names.values().cloned().collect();
        bodies.sort();
        colliders.sort();
        assert_eq!(bodies, colliders);
        bodies
    };

    let mut scene = Physics::new([0., -9.81, 0.]);
    scene.add(input("a")).unwrap();
    scene.add(input("b")).unwrap();
    let original = scene.by_name["a"];
    let saved = scene.checkpoint();
    let mut fork = scene.checkpoint().into_physics();
    assert!(shared(&scene, &saved.0) && shared(&scene, &fork));

    fork.remove("missing");
    assert!(fork.add(input("a")).is_err());
    assert!(shared(&scene, &fork));

    fork.remove("a");
    assert!(!shared(&scene, &fork));
    assert_eq!(ids(&fork), ["b"]);
    assert_eq!(ids(&scene), ["a", "b"]);

    fork.add(input("a")).unwrap();
    fork.remove("b");
    assert_ne!(fork.by_name["a"], original);
    assert_eq!(scene.by_name["a"], original);
    assert_eq!(ids(&fork), ["a"]);
    assert_eq!(ids(&scene), ["a", "b"]);

    scene.add(input("c")).unwrap();
    assert!(!shared(&scene, &saved.0));
    assert_eq!(ids(&scene), ["a", "b", "c"]);
    assert_eq!(ids(&saved.0), ["a", "b"]);

    scene.restore(saved);
    assert_eq!(ids(&scene), ["a", "b"]);
    assert_eq!(scene.by_name["a"], original);
    assert_eq!(scene.names[&scene.bodies[original].colliders()[0]], "a");
    assert_eq!(ids(&fork), ["a"]);
}
