// Copyright 2022 the Vello Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

use std::collections::HashMap;
use std::hash::Hash;
use std::hash::Hasher;

use peniko::color::cache_key::{BitEq, BitHash, CacheKey};
use peniko::color::{ColorSpaceTag, HueDirection, Srgb};
use peniko::{ColorStop, ColorStops, Gradient, InterpolationAlphaSpace};

const N_SAMPLES: usize = 512;
const RETAINED_COUNT: usize = 64;

/// Data and dimensions for a set of resolved gradient ramps.
#[derive(Copy, Clone, Debug, Default)]
pub struct Ramps<'a> {
    pub data: &'a [u32],
    pub width: u32,
    pub height: u32,
}

/// sarko patch: how a gradient interpolates between stops. Upstream keyed and built ramps on
/// the alpha space alone and always interpolated in sRGB, ignoring `Gradient::interpolation_cs`
/// and `hue_direction` (vello_cpu honours them): CSS `<color-interpolation-method>`, whose
/// default is oklab for modern colour syntax, rendered differently on the GPU.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Interpolation {
    pub cs: ColorSpaceTag,
    pub hue: HueDirection,
    pub alpha: InterpolationAlphaSpace,
}

impl Interpolation {
    pub fn of(gradient: &Gradient) -> Self {
        Self {
            cs: gradient.interpolation_cs,
            hue: gradient.hue_direction,
            alpha: gradient.interpolation_alpha_space,
        }
    }
}

/// Cache key for gradient color ramps based on color-affecting properties.
#[derive(Debug, Clone)]
struct GradientCacheKey {
    /// The color stops (offsets + colors).
    pub stops: ColorStops,
    /// sarko patch: colour space, hue direction and alpha space (was the alpha space only).
    pub interpolation: Interpolation,
}

impl BitHash for GradientCacheKey {
    fn bit_hash<H: Hasher>(&self, state: &mut H) {
        self.stops.bit_hash(state);
        self.interpolation.cs.hash(state);
        (self.interpolation.hue as u8).hash(state);
        core::mem::discriminant(&self.interpolation.alpha).hash(state);
    }
}

impl BitEq for GradientCacheKey {
    fn bit_eq(&self, other: &Self) -> bool {
        self.stops.bit_eq(&other.stops) && self.interpolation == other.interpolation
    }
}

#[derive(Default)]
pub(crate) struct RampCache {
    epoch: u64,
    map: HashMap<CacheKey<GradientCacheKey>, (u32, u64)>,
    data: Vec<u32>,
}

impl RampCache {
    pub(crate) fn maintain(&mut self) {
        self.epoch += 1;
        if self.map.len() > RETAINED_COUNT {
            self.map
                .retain(|_key, value| value.0 < RETAINED_COUNT as u32);
            self.data.truncate(RETAINED_COUNT * N_SAMPLES);
        }
    }

    pub(crate) fn add(
        &mut self,
        interpolation: Interpolation,
        stops: &[ColorStop],
    ) -> u32 {
        let key = CacheKey(GradientCacheKey {
            stops: stops.into(),
            interpolation,
        });
        if let Some(entry) = self.map.get_mut(&key) {
            entry.1 = self.epoch;
            entry.0
        } else if self.map.len() < RETAINED_COUNT {
            let id = (self.data.len() / N_SAMPLES) as u32;
            self.data
                .extend(make_ramp(stops, interpolation));
            self.map.insert(key, (id, self.epoch));
            id
        } else {
            let mut reuse = None;
            for (stops, (id, epoch)) in &self.map {
                if *epoch + 2 < self.epoch {
                    reuse = Some((stops.to_owned(), *id));
                    break;
                }
            }
            if let Some((old_stops, id)) = reuse {
                self.map.remove(&old_stops);
                let start = id as usize * N_SAMPLES;
                for (dst, src) in self.data[start..start + N_SAMPLES]
                    .iter_mut()
                    .zip(make_ramp(stops, interpolation))
                {
                    *dst = src;
                }
                self.map.insert(key, (id, self.epoch));
                id
            } else {
                let id = (self.data.len() / N_SAMPLES) as u32;
                self.data
                    .extend(make_ramp(stops, interpolation));
                self.map.insert(key, (id, self.epoch));
                id
            }
        }
    }

    pub(crate) fn ramps(&self) -> Ramps<'_> {
        Ramps {
            data: &self.data,
            width: N_SAMPLES as u32,
            height: (self.data.len() / N_SAMPLES) as u32,
        }
    }
}

fn make_ramp(
    stops: &[ColorStop],
    interpolation: Interpolation,
) -> impl Iterator<Item = u32> + '_ {
    let mut last_u = 0.0;
    let mut last_c = stops[0].color.to_alpha_color::<Srgb>();
    let mut this_u = last_u;
    let mut this_c = last_c;
    // sarko patch: the stops' own colours, for interpolating outside sRGB.
    let mut last_d = stops[0].color;
    let mut this_d = last_d;
    let srgb = interpolation.cs == ColorSpaceTag::Srgb;
    let mut j = 0;
    (0..N_SAMPLES).map(move |i| {
        let u = (i as f32) / (N_SAMPLES - 1) as f32;
        while u > this_u {
            last_u = this_u;
            last_c = this_c;
            last_d = this_d;
            if let Some(s) = stops.get(j + 1) {
                this_u = s.offset;
                this_c = s.color.to_alpha_color::<Srgb>();
                this_d = s.color;
                j += 1;
            } else {
                break;
            }
        }
        let du = this_u - last_u;
        // sarko patch: a segment between identical colours is solid (see vello_common
        // encode.rs solid_or: `longer hue` would otherwise turn it into a full hue turn).
        let c = if du < 1e-9 || (!srgb && last_d.bit_eq(&this_d)) {
            this_c
        } else {
            let t = (u - last_u) / du;
            match interpolation.alpha {
                // sarko patch: other spaces go through `color`'s CSS interpolation (convert,
                // premultiply, fix up hues per direction). Runs only when a ramp is built; the
                // cache keeps ramps across frames.
                InterpolationAlphaSpace::Premultiplied if !srgb => last_d
                    .interpolate(this_d, interpolation.cs, interpolation.hue)
                    .eval(t)
                    .to_alpha_color::<Srgb>(),
                InterpolationAlphaSpace::Unpremultiplied if !srgb => last_d
                    .interpolate_unpremultiplied(this_d, interpolation.cs, interpolation.hue)
                    .eval(t)
                    .to_alpha_color::<Srgb>(),
                InterpolationAlphaSpace::Premultiplied => {
                    last_c.lerp(this_c, t, HueDirection::default())
                }
                InterpolationAlphaSpace::Unpremultiplied => last_c + (this_c - last_c) * t,
            }
        };
        c.premultiply().to_rgba8().to_u32()
    })
}
