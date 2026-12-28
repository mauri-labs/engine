//! SDK services for applications with an existing window and game-specific GPU passes.
#[cfg(feature = "baking")]
pub mod baking;
#[cfg(feature = "physics")]
pub use engine_camera::camera;
#[cfg(feature = "physics")]
pub use engine_physics::collision;
#[cfg(feature = "gpu")]
pub mod frame;
#[cfg(feature = "gpu")]
pub mod gpu;
#[cfg(feature = "walk")]
pub use engine_character::walk;

#[cfg(feature = "animation")]
pub use engine_animation::animation;
#[cfg(feature = "animation")]
pub use engine_animation::crowd;

#[cfg(feature = "environment")]
pub use engine_foundation::environment;
pub mod quality;
pub mod pose_quality;
pub mod texture;

pub use engine_time::{FixedClock,FIXED_SECONDS};

#[cfg(feature = "streaming")]
pub use engine_streaming::streaming;

#[cfg(all(feature = "physics", feature = "streaming"))]
pub mod sector_boxes;

#[cfg(feature = "gpu")]
pub mod bands;
#[cfg(feature = "gpu")]
pub mod packed;
#[cfg(feature = "gpu")]
pub mod planar;
#[cfg(feature = "gpu")]
pub mod scenery;
#[cfg(feature = "gpu")]
pub mod sunlight;

#[cfg(feature = "gpu")]
pub mod coverage;
#[cfg(feature = "gpu")]
pub mod hiz;

#[cfg(all(feature = "animation", feature = "physics"))]
pub use engine_interaction::interaction;

#[cfg(any(feature = "gpu", feature = "physics"))]
pub use engine_camera::orbit;

#[cfg(feature="walk")]
pub use engine_character::{water,traversal};

#[cfg(feature="walk")]
pub use engine_interaction::{catalog,placement,reaction,seating,surfaces,vehicle};
