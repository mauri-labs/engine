//! Linear incident light on two or six axes. Zones blend in author order.
//! The camera samples exposure separately from each surface's illumination.
use serde::{Deserialize, Serialize};

pub const MAX_ZONES: usize = 8;
pub const MAX_CONTACTS: usize = 8;
pub const CONTACT_OFFSET: usize = 12 + MAX_ZONES * 16;
const SIDE_OFFSET: usize = CONTACT_OFFSET + MAX_CONTACTS * 8;
pub const UNIFORM_FLOATS: usize = SIDE_OFFSET + (MAX_ZONES + 1) * 16;
pub const WGSL: &str = include_str!("environment.wgsl");

fn one() -> f32 {
    1.
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IncidentLight {
    /// Diffuse irradiance along +X, -X, +Z, -Z. None preserves vertical interpolation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sides: Option<[[f32; 3]; 4]>,
    pub sky: [f32; 3],
    pub ground: [f32; 3],
    #[serde(default = "one")]
    pub sun: f32,
    #[serde(default)]
    pub exposure_ev: f32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LightZone {
    pub min: [f32; 3],
    pub max: [f32; 3],
    pub fade: f32,
    pub light: IncidentLight,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContactShadow {
    pub entity: String,
    #[serde(default)]
    pub offset: [f32; 3],
    pub radius: f32,
    pub height: f32,
    pub strength: f32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Environment {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reflection: Option<ReflectionProbe>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reflections: Vec<ReflectionProbe>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lightmap: Option<PlanarLightmap>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lightmaps: Vec<PlanarLightmap>,
    #[serde(default)]
    pub contacts: Vec<ContactShadow>,
    #[serde(default)]
    pub adaptation_seconds: f32,
    pub outside: IncidentLight,
    #[serde(default)]
    pub zones: Vec<LightZone>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanarLightmap {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receiver: Option<String>,
    #[serde(default)]
    pub origin: [f32; 3],
    #[serde(default)]
    pub axis: String,
    #[serde(default)]
    pub size: [f32; 2],
    #[serde(default)]
    pub thickness: f32,
    pub resolution: u32,
    pub pixels: Vec<[f32; 3]>,
}
impl PlanarLightmap {
    pub fn validate(&self) -> Result<(), String> {
        if let Some(id) = &self.receiver {
            if id.is_empty()
                || !self.axis.is_empty()
                || !(2..=16).contains(&self.resolution)
                || self.pixels.len() != (self.resolution * self.resolution) as usize
                || !self
                    .pixels
                    .iter()
                    .flatten()
                    .all(|v| v.is_finite() && *v >= 0.)
            {
                return Err("Invalid UV lightmap".into());
            }
            return Ok(());
        }
        if !matches!(self.axis.as_str(), "x" | "y" | "z" | "-x" | "-y" | "-z")
            || !(2..=16).contains(&self.resolution)
            || self.pixels.len() != (self.resolution * self.resolution) as usize
            || !self.origin.iter().all(|v| v.is_finite())
            || !self
                .size
                .into_iter()
                .chain([self.thickness])
                .all(|v| v.is_finite() && v > 0.)
            || !self
                .pixels
                .iter()
                .flatten()
                .all(|v| v.is_finite() && *v >= 0.)
        {
            return Err("Invalid planar lightmap".into());
        }
        Ok(())
    }
}
impl IncidentLight {
    fn valid(self) -> bool {
        self.sky
            .into_iter()
            .chain(self.ground)
            .chain(self.sides.into_iter().flatten().flatten())
            .chain([self.sun])
            .all(|v| v.is_finite() && v >= 0.)
            && (-12.0..=12.).contains(&self.exposure_ev)
    }
    fn horizontal(self) -> [[f32; 3]; 4] {
        self.sides
            .unwrap_or([std::array::from_fn(|i| (self.sky[i] + self.ground[i]) * 0.5); 4])
    }
    /// Unit world normal. Evaluate before zone blending to preserve legacy gradients.
    pub fn diffuse(self, [x, y, z]: [f32; 3]) -> [f32; 3] {
        if let Some(s) = self.sides {
            let top = if y >= 0. { self.sky } else { self.ground };
            return std::array::from_fn(|i| {
                x * x * s[usize::from(x < 0.)][i]
                    + y * y * top[i]
                    + z * z * s[2 + usize::from(z < 0.)][i]
            });
        }
        std::array::from_fn(|i| self.ground[i] + (self.sky[i] - self.ground[i]) * (y * 0.5 + 0.5))
    }
    fn blend(self, other: Self, t: f32) -> Self {
        if t <= 0. {
            return self;
        }
        if t >= 1. {
            return other;
        }
        let mix = |a: f32, b: f32| a + (b - a) * t;
        Self {
            sides: if self.sides.is_none() && other.sides.is_none() {
                None
            } else {
                let (a, b) = (self.horizontal(), other.horizontal());
                Some(std::array::from_fn(|j| {
                    std::array::from_fn(|i| mix(a[j][i], b[j][i]))
                }))
            },
            sky: std::array::from_fn(|i| mix(self.sky[i], other.sky[i])),
            ground: std::array::from_fn(|i| mix(self.ground[i], other.ground[i])),
            sun: mix(self.sun, other.sun),
            exposure_ev: mix(self.exposure_ev, other.exposure_ev),
        }
    }
}

impl LightZone {
    pub fn weight(&self, p: [f32; 3]) -> f32 {
        let distance = (0..3)
            .map(|i| (self.min[i] - p[i]).max(p[i] - self.max[i]).max(0.).powi(2))
            .sum::<f32>()
            .sqrt();
        let t = (1. - distance / self.fade).clamp(0., 1.);
        t * t * (3. - 2. * t)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReflectionProbe {
    pub position: [f32; 3],
    pub min: [f32; 3],
    pub max: [f32; 3],
    pub fade: f32,
    pub resolution: u32,
    pub scale: f32,
    pub rgb: String,
}
impl ReflectionProbe {
    pub fn validate(&self) -> Result<(), String> {
        if !matches!(self.resolution, 4 | 8 | 16 | 32 | 64 | 128)
            || self.rgb.len() != 12 * (4 * self.resolution as usize * self.resolution as usize - 1)
            || !self.rgb.bytes().all(|b| b.is_ascii_hexdigit())
            || !(self.fade.is_finite()
                && self.fade > 0.
                && self.scale.is_finite()
                && self.scale > 0.)
            || !(0..3).all(|i| {
                self.min[i].is_finite()
                    && self.max[i].is_finite()
                    && self.min[i] < self.position[i]
                    && self.position[i] < self.max[i]
            })
        {
            return Err("Invalid reflection cube or bounds".into());
        }
        Ok(())
    }
}
pub const MAX_MAPS: usize = 8;
pub const MAX_TEXELS: usize = 768;
impl Environment {
    pub fn probes(&self) -> &[ReflectionProbe] {
        self.reflection
            .as_ref()
            .map(std::slice::from_ref)
            .unwrap_or(&self.reflections)
    }
    pub fn maps(&self) -> &[PlanarLightmap] {
        self.lightmap
            .as_ref()
            .map(std::slice::from_ref)
            .unwrap_or(&self.lightmaps)
    }
    pub fn validate(&self) -> Result<(), String> {
        if self.reflection.is_some() && !self.reflections.is_empty() {
            return Err("Choose reflection or reflections".into());
        }
        if self.probes().len() > 2 {
            return Err("At most two reflection probes".into());
        }
        for probe in self.probes() {
            probe.validate()?;
        }
        if self.lightmap.is_some() && !self.lightmaps.is_empty() {
            return Err("Choose lightmap or lightmaps".into());
        }
        if self.maps().len() > MAX_MAPS
            || self.maps().iter().map(|m| m.pixels.len()).sum::<usize>() > MAX_TEXELS
        {
            return Err("Planar lightmap budget exceeded".into());
        }
        for (i, map) in self.maps().iter().enumerate() {
            if map.receiver.is_some() && self.maps()[..i].iter().any(|m| m.receiver == map.receiver)
            {
                return Err("Duplicate atlas receiver".into());
            }
            map.validate()?;
        }
        if !self.outside.valid() || self.zones.len() > MAX_ZONES {
            return Err("Invalid outside light or too many light zones".into());
        }
        if !self.adaptation_seconds.is_finite()
            || self.adaptation_seconds < 0.
            || self.contacts.len() > MAX_CONTACTS
            || self.contacts.iter().any(|c| {
                c.entity.trim().is_empty()
                    || !c.offset.iter().all(|v| v.is_finite())
                    || !c.radius.is_finite()
                    || c.radius <= 0.
                    || !c.height.is_finite()
                    || c.height <= 0.
                    || !(0.0..=1.).contains(&c.strength)
            })
        {
            return Err("Invalid exposure adaptation or contact shadow".into());
        }
        for (i, z) in self.zones.iter().enumerate() {
            if !z.light.valid()
                || !z.fade.is_finite()
                || z.fade <= 0.
                || !(0..3)
                    .all(|j| z.min[j].is_finite() && z.max[j].is_finite() && z.min[j] < z.max[j])
            {
                return Err(format!("Invalid light zone {i}"));
            }
        }
        Ok(())
    }
    pub fn diffuse(&self, p: [f32; 3], normal: [f32; 3]) -> [f32; 3] {
        self.zones
            .iter()
            .take(MAX_ZONES)
            .fold(self.outside.diffuse(normal), |a, z| {
                let b = z.light.diffuse(normal);
                let t = z.weight(p);
                std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t)
            })
    }
    /// Blended cardinal samples and exposure. For arbitrary normals use diffuse.
    pub fn sample(&self, p: [f32; 3]) -> IncidentLight {
        self.zones
            .iter()
            .take(MAX_ZONES)
            .fold(self.outside, |light, z| light.blend(z.light, z.weight(p)))
    }
    /// Resolve world-space anchors after animation. Hidden or absent entities
    /// consume no shading slots. The offset is specified in world units.
    pub fn write_contacts(
        &self,
        out: &mut [f32],
        mut position: impl FnMut(&str) -> Option<[f32; 3]>,
    ) {
        let mut count = 0;
        for c in self.contacts.iter().take(MAX_CONTACTS) {
            let Some(p) = position(&c.entity) else {
                continue;
            };
            let start = CONTACT_OFFSET + count * 8;
            for i in 0..3 {
                out[start + i] = p[i] + c.offset[i];
            }
            out[start + 3] = c.radius;
            out[start + 4] = c.height;
            out[start + 5] = c.strength;
            count += 1;
        }
        out[9] = count as f32;
    }

    /// Three global vec4s followed by four vec4s per zone. Negative count disables
    /// the environment and preserves legacy ambient shading exactly.
    pub fn uniforms(environment: Option<&Self>, eye: [f32; 3]) -> [f32; UNIFORM_FLOATS] {
        let mut out = [0.; UNIFORM_FLOATS];
        out[3] = 1.;
        out[7] = -1.;
        let Some(env) = environment else { return out };
        out[..3].copy_from_slice(&env.outside.sky);
        out[3] = env.sample(eye).exposure_ev.exp2();
        out[4..7].copy_from_slice(&env.outside.ground);
        out[7] = env.zones.len().min(MAX_ZONES) as f32;
        out[8] = env.outside.sun;
        out[10] =
            if env.outside.sides.is_some() || env.zones.iter().any(|z| z.light.sides.is_some()) {
                1.
            } else {
                0.
            };
        for (dst, light) in out[SIDE_OFFSET..]
            .chunks_exact_mut(16)
            .zip(std::iter::once(&env.outside).chain(env.zones.iter().map(|z| &z.light)))
        {
            if let Some(sides) = light.sides {
                for (slot, rgb) in dst.chunks_exact_mut(4).zip(sides) {
                    slot[..3].copy_from_slice(&rgb);
                }
                dst[3] = 1.;
            }
        }
        for (dst, z) in out[12..CONTACT_OFFSET].chunks_exact_mut(16).zip(&env.zones) {
            dst[..3].copy_from_slice(&z.min);
            dst[3] = z.fade;
            dst[4..7].copy_from_slice(&z.max);
            dst[7] = z.light.sun;
            dst[8..11].copy_from_slice(&z.light.sky);
            dst[12..15].copy_from_slice(&z.light.ground);
        }
        out
    }
}

/// Smooth camera exposure in stops using simulation time. Rewinds reset history.
#[derive(Default)]
pub struct Exposure(pub Option<(f32, f32)>);
impl Exposure {
    pub fn update(&mut self, time: f32, target_ev: f32, seconds: f32) -> f32 {
        let ev = match self.0 {
            Some((last, previous)) if time >= last && seconds > 0. => {
                target_ev + (previous - target_ev) * (-(time - last) / seconds).exp()
            }
            _ => target_ev,
        };
        self.0 = Some((time, ev));
        ev.exp2()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn high_resolution_probes_require_the_full_mip_chain() {
        for resolution in [64, 128, 256] {
            let mut probe = ReflectionProbe {
                position: [0.; 3],
                min: [-1.; 3],
                max: [1.; 3],
                fade: 1.,
                resolution,
                scale: 2.,
                rgb: "00".repeat(6 * (4 * resolution as usize * resolution as usize - 1)),
            };
            assert_eq!(probe.validate().is_ok(), resolution <= 128);
            probe.rgb.truncate(probe.rgb.len() - 2);
            assert!(probe.validate().is_err());
        }
    }

    #[test]
    fn adaptation_is_independent_of_frame_count() {
        let mut a = Exposure::default();
        let mut b = Exposure::default();
        a.update(0., 0., 1.);
        b.update(0., 0., 1.);
        b.update(0.5, 2., 1.);
        assert!((a.update(1., 2., 1.) - b.update(1., 2., 1.)).abs() < 1e-5);
        assert_eq!(a.update(0., 2., 1.), 4.);
    }
    #[test]
    fn doorway_blends_stops_and_keeps_surface_light_local() {
        let outside = IncidentLight {
            sides: None,
            sky: [1.; 3],
            ground: [0.2; 3],
            sun: 1.,
            exposure_ev: 0.,
        };
        let inside = IncidentLight {
            sides: None,
            sky: [0.2; 3],
            ground: [0.1; 3],
            sun: 0.,
            exposure_ev: 2.,
        };
        let mut env = Environment {
            reflection: None,
            reflections: vec![],
            lightmap: None,
            lightmaps: vec![],
            contacts: vec![],
            adaptation_seconds: 0.,
            outside,
            zones: vec![LightZone {
                min: [0.; 3],
                max: [2.; 3],
                fade: 2.,
                light: inside,
            }],
        };
        env.validate().unwrap();
        assert_eq!(env.sample([-2., 1., 1.]).sun, 1.);
        assert_eq!(env.sample([1.; 3]).sun, 0.);
        let eye = [-1., 1., 1.];
        assert_eq!(env.sample(eye).sun, 0.5);
        let data = Environment::uniforms(Some(&env), eye);
        assert_eq!((data[3], data[7], data[15], data[19]), (2., 1., 2., 0.));
        assert_eq!(Environment::uniforms(None, eye)[7], -1.);
        env.zones[0].light.sides = Some([[1., 0., 0.], [0., 1., 0.], [0., 0., 1.], [0.; 3]]);
        let data = Environment::uniforms(Some(&env), eye);
        assert_eq!(data[10], 1.);
        assert_eq!(data[SIDE_OFFSET + 3], 0.);
        assert_eq!(&data[SIDE_OFFSET + 16..SIDE_OFFSET + 20], &[1., 0., 0., 1.]);
        assert_eq!(env.diffuse([1.; 3], [-1., 0., 0.]), [0., 1., 0.]);
        let n = [0.6, 0.8, 0.];
        let mixed = env.diffuse(eye, n);
        for (a, b) in mixed.into_iter().zip([0.704, 0.524, 0.524]) {
            assert!((a - b).abs() < 1e-5);
        }
        env.zones[0].light.sides.as_mut().unwrap()[0][0] = -1.;
        assert!(env.validate().is_err());
        env.zones[0].light.sides = None;
        env.zones[0].fade = 0.;
        assert!(env.validate().is_err());
    }
}
