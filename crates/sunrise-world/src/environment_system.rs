//! `EnvironmentAttributeSystem`: each attribute's value is its default run through a stack of
//! layers, in the order they were added: the dimension's attributes (constant), the biome's
//! (positional, mixed across nearby biomes for the visual attributes), timelines and the weather
//! (time-based). Also `WeatherAttributes`, `SpatialAttributeInterpolator` and `GaussianSampler`.
use crate::environment_attributes::{Attribute, AttributeMap, Entry, Lerp, Value};
use crate::environment_timeline::{Timeline, TrackSampler};
use sunrise_core::fast_hash::FxHashMap;

/// `SpatialAttributeInterpolator`: biome attribute maps with their summed weights, in the order
/// they were first seen. The same map (by identity) only adds to its weight.
#[derive(Default)]
pub struct BiomeBlend<'a> {
    weights: Vec<(&'a AttributeMap, f64)>,
}

impl<'a> BiomeBlend<'a> {
    pub fn clear(&mut self) {
        self.weights.clear();
    }

    /// `SpatialAttributeInterpolator.accumulate`.
    pub fn accumulate(&mut self, weight: f64, attributes: &'a AttributeMap) {
        match self
            .weights
            .iter_mut()
            .find(|(m, _)| std::ptr::eq(*m, attributes))
        {
            Some((_, w)) => *w += weight,
            None => self.weights.push((attributes, weight)),
        }
    }

    /// `SpatialAttributeInterpolator.applyAttributeLayer`: each map applied to `base`, folded by
    /// the type's spatial lerp at `weight / weight so far`.
    pub fn apply(&self, attribute: &Attribute, base: &Value) -> Value {
        match self.weights.as_slice() {
            [] => base.clone(),
            [(map, _)] => map.apply(attribute, base),
            [(first, first_weight), rest @ ..] => {
                let mut result = first.apply(attribute, base);
                let mut accumulated = *first_weight;
                for (map, weight) in rest {
                    let value = map.apply(attribute, base);
                    accumulated += weight;
                    result = attribute.lerp(
                        Lerp::Spatial,
                        (weight / accumulated) as f32,
                        &result,
                        &value,
                    );
                }
                result
            }
        }
    }
}

/// `GaussianSampler.sample` over the 4x4x4 cells around `position`, in blocks: a 6x6x6 kernel,
/// z then x then y, handing over each cell's centre block and its weight.
pub fn gaussian_sample(position: [f64; 3], mut accumulate: impl FnMut([i32; 3], f64)) {
    const KERNEL: [f64; 7] = [0.0, 1.0, 4.0, 6.0, 4.0, 1.0, 0.0];
    let p = position.map(|c| c * 0.25 - 0.5);
    let integral = p.map(|c| c.floor() as i32);
    let relative: [f64; 3] = std::array::from_fn(|i| p[i] - f64::from(integral[i]));
    // `Mth.lerp(double)`: `p0 + alpha * (p1 - p0)`.
    let weight =
        |axis: usize, i: usize| KERNEL[i + 1] + relative[axis] * (KERNEL[i] - KERNEL[i + 1]);
    // Far outside the world the coordinates wrap, as Java's ints do.
    let centre = |axis: usize, i: usize| {
        let cell = integral[axis].wrapping_add(i as i32 - 2);
        cell.wrapping_mul(4).wrapping_add(2)
    };
    for z in 0..6 {
        let (wz, bz) = (weight(2, z), centre(2, z));
        for x in 0..6 {
            let (wx, bx) = (weight(0, x), centre(0, x));
            for y in 0..6 {
                let (wy, by) = (weight(1, y), centre(1, y));
                accumulate([bx, by, bz], wx * wy * wz);
            }
        }
    }
}

/// What a query knows about where and when it is.
pub struct Conditions<'a, 'b> {
    /// `Level.getRainLevel(1)` and `getThunderLevel(1)`.
    pub rain: f32,
    pub thunder: f32,
    /// The biomes around the position, for spatially interpolated attributes.
    pub blend: Option<&'b BiomeBlend<'a>>,
    /// The attributes of the biome stored for the block at the position.
    pub biome: Option<&'a AttributeMap>,
    /// `ClockManager.getInstance(clock).totalTicks()` for a `WorldClock` id.
    pub clock: &'b dyn Fn(&str) -> i64,
    /// A second biome group that applies after the weather (resource packs' biome
    /// `post_process` layers): its mix and the map at the position, as for the biome layer.
    pub post_blend: Option<&'b BiomeBlend<'a>>,
    pub post_biome: Option<&'a AttributeMap>,
}

enum Layer {
    Constant(Entry),
    Biome,
    /// A biome group after the weather, read from `Conditions::post_blend` / `post_biome`.
    BiomePost,
    Track {
        sampler: TrackSampler,
        clock: String,
    },
    Weather {
        rain: Option<Entry>,
        thunder: Option<Entry>,
    },
}

/// `EnvironmentAttributeSystem.Builder`.
#[derive(Default)]
pub struct Builder {
    layers: FxHashMap<&'static str, (&'static Attribute, Vec<Layer>)>, // LOOKUP
}

impl Builder {
    fn push(&mut self, attribute: &'static Attribute, layer: Layer) {
        self.layers
            .entry(attribute.id)
            .or_insert((attribute, Vec::new()))
            .1
            .push(layer);
    }

    /// `addConstantLayer(EnvironmentAttributeMap)`: the dimension type's attributes.
    pub fn constant_layer(&mut self, map: &AttributeMap) -> &mut Self {
        for attribute in map.attributes() {
            if let Some(entry) = map.get(attribute) {
                self.push(attribute, Layer::Constant(entry.clone()));
            }
        }
        self
    }

    /// `addBiomeLayer`: a positional layer for every attribute some biome has.
    pub fn biome_layer<'m>(
        &mut self,
        biomes: impl IntoIterator<Item = &'m AttributeMap>,
    ) -> &mut Self {
        for map in biomes {
            for attribute in map.attributes() {
                self.biome_attribute(attribute);
            }
        }
        self
    }

    /// Include a biome attribute whose map can come from a level's live registry.
    pub fn biome_attribute(&mut self, attribute: &'static Attribute) {
        let layers = &mut self
            .layers
            .entry(attribute.id)
            .or_insert_with(|| (attribute, Vec::new()))
            .1;
        // ORDER-FREE: any()
        if !layers.iter().any(|layer| matches!(layer, Layer::Biome)) {
            layers.push(Layer::Biome);
        }
    }

    /// `EnvironmentAttributeSystem.Builder.addTimelineLayer`: a time-based layer per track
    /// (`Timeline.createTrackSampler`), reading the timeline's clock.
    pub fn timeline_layer(&mut self, timeline: &Timeline) -> &mut Self {
        for track in &timeline.tracks {
            let sampler = track.sampler(timeline.period);
            self.push(
                track.attribute,
                Layer::Track {
                    sampler,
                    clock: timeline.clock.clone(),
                },
            );
        }
        self
    }

    /// `WeatherAttributes.addBuiltinLayers`: a weather layer for every attribute rain or
    /// thunder changes.
    pub fn weather_layers(&mut self) -> &mut Self {
        let (rain, thunder) = weather_maps();
        self.weather_layers_with(&rain, &thunder)
    }

    /// The weather layers over other rain and thunder maps (vanilla's, as a resource pack
    /// changed them).
    pub fn weather_layers_with(
        &mut self,
        rain: &AttributeMap,
        thunder: &AttributeMap,
    ) -> &mut Self {
        let attributes: Vec<_> = rain.attributes().chain(thunder.attributes()).collect();
        let mut seen: Vec<&'static str> = Vec::new();
        for attribute in attributes {
            if !seen.contains(&attribute.id) {
                seen.push(attribute.id);
                self.weather_layer(
                    attribute,
                    rain.get(attribute).cloned(),
                    thunder.get(attribute).cloned(),
                );
            }
        }
        self
    }

    /// A positional layer, after those added before it, for every attribute some biome's
    /// post-process map sets (a resource pack's biome `post_process` group, not vanilla).
    pub fn biome_post_layer<'m>(
        &mut self,
        biomes: impl IntoIterator<Item = &'m AttributeMap>,
    ) -> &mut Self {
        let mut seen: Vec<&'static str> = Vec::new();
        for map in biomes {
            for attribute in map.attributes() {
                if !seen.contains(&attribute.id) {
                    seen.push(attribute.id);
                    self.push(attribute, Layer::BiomePost);
                }
            }
        }
        self
    }

    /// `WeatherAttributes.addLayer`: the attribute's rain and thunder entries, applied by
    /// [`weather`] when the layer runs.
    fn weather_layer(
        &mut self,
        attribute: &'static Attribute,
        rain: Option<Entry>,
        thunder: Option<Entry>,
    ) {
        self.push(attribute, Layer::Weather { rain, thunder });
    }

    /// `bakeLayerSampler`: leading constant layers fold into the base value.
    pub fn build(self) -> System {
        let samplers = self
            .layers
            .into_iter()
            .filter_map(|(id, (attribute, layers))| {
                let mut base = attribute.default_value()?;
                let mut layers = layers.into_iter().peekable();
                // A pack's dynamic entry changes with the frame: it stays a layer.
                while let Some(Layer::Constant(entry)) = layers.peek()
                    && !matches!(entry, Entry::Dynamic(_))
                {
                    base = entry.apply(&base);
                    layers.next();
                }
                let layers: Vec<Layer> = layers.collect();
                let positional = layers
                    .iter()
                    .any(|l| matches!(l, Layer::Biome | Layer::BiomePost));
                Some((
                    id,
                    Sampler {
                        attribute,
                        base,
                        layers,
                        positional,
                    },
                ))
            })
            .collect();
        System { samplers }
    }
}

struct Sampler {
    attribute: &'static Attribute,
    base: Value,
    layers: Vec<Layer>,
    positional: bool,
}

impl Sampler {
    /// `ValueSampler.computeValuePositional` / `computeValueNotPositional`, then
    /// `sanitizeValue`.
    fn compute(&self, conditions: &Conditions, positional: bool) -> Value {
        let attribute = self.attribute;
        let mut result = self.base.clone();
        for layer in &self.layers {
            result = match layer {
                Layer::Constant(entry) => entry.apply(&result),
                Layer::Track { sampler, clock } => {
                    sampler.apply(&result, (conditions.clock)(clock))
                }
                Layer::Biome if !positional => result,
                // `addBiomeLayerForAttribute`'s positional layer.
                Layer::Biome => match conditions.blend {
                    Some(blend) if attribute.spatially_interpolated() => {
                        blend.apply(attribute, &result)
                    }
                    _ => match conditions.biome {
                        Some(map) => map.apply(attribute, &result),
                        None => result,
                    },
                },
                Layer::Weather { rain, thunder } => {
                    weather(attribute, result, rain, thunder, conditions)
                }
                Layer::BiomePost if !positional => result,
                Layer::BiomePost => match conditions.post_blend {
                    Some(blend) if attribute.spatially_interpolated() => {
                        blend.apply(attribute, &result)
                    }
                    _ => match conditions.post_biome {
                        Some(map) => map.apply(attribute, &result),
                        None => result,
                    },
                },
            };
        }
        attribute.sanitize(result)
    }
}

/// The time-based layer `WeatherAttributes.addLayer` adds: rain counts only the part thunder
/// doesn't cover, and each blends in by the type's state-change lerp.
fn weather(
    attribute: &Attribute,
    mut result: Value,
    rain: &Option<Entry>,
    thunder: &Option<Entry>,
    conditions: &Conditions,
) -> Value {
    let thunder_level = conditions.thunder;
    let rain_level = conditions.rain - thunder_level;
    if let Some(entry) = rain.as_ref().filter(|_| rain_level > 0.0) {
        let rained = entry.apply(&result);
        result = attribute.lerp(Lerp::StateChange, rain_level, &result, &rained);
    }
    if let Some(entry) = thunder.as_ref().filter(|_| thunder_level > 0.0) {
        let stormed = entry.apply(&result);
        result = attribute.lerp(Lerp::StateChange, thunder_level, &result, &stormed);
    }
    result
}

/// `EnvironmentAttributeSystem`.
pub struct System {
    samplers: FxHashMap<&'static str, Sampler>, // LOOKUP
}

impl System {
    /// `getValue(attribute, pos, biomeInterpolator)`: the default when no layer has the
    /// attribute (or its type isn't ported).
    pub fn value(&self, attribute: &Attribute, conditions: &Conditions) -> Option<Value> {
        match self.samplers.get(attribute.id) {
            Some(sampler) => Some(sampler.compute(conditions, sampler.positional)),
            None => attribute.default_value(),
        }
    }

    /// `getDimensionValue`: positional layers are skipped.
    pub fn dimension_value(&self, attribute: &Attribute, conditions: &Conditions) -> Option<Value> {
        match self.samplers.get(attribute.id) {
            Some(sampler) => Some(sampler.compute(conditions, false)),
            None => attribute.default_value(),
        }
    }
}

/// `ARGB.as8BitChannel` then `from8BitChannel`: a float color channel through a byte.
fn byte_channel(v: f32) -> f32 {
    (v * 255.0).floor() / 255.0
}

/// `WeatherAttributes.RAIN` and `THUNDER`.
pub fn weather_maps() -> (AttributeMap, AttributeMap) {
    use crate::environment_attributes::attribute;
    // `Timelines.NIGHT_SKY_LIGHT_COLOR`: `colorFromFloat(1, 0.48, 0.48, 1)`.
    let night = [byte_channel(0.48), byte_channel(0.48), 1.0];
    let map = |gray: (f32, f32), fog: f32, blue: f32, cloud: (f32, f32), alpha: f32| {
        let tint = [byte_channel(fog), byte_channel(fog), byte_channel(blue)];
        let entries = [
            (
                "visual/sky_color",
                Entry::BlendToGray {
                    brightness: gray.0,
                    factor: gray.1,
                },
            ),
            ("visual/fog_color", Entry::Multiply(Value::Rgb(tint))),
            (
                "visual/cloud_color",
                Entry::BlendToGray {
                    brightness: cloud.0,
                    factor: cloud.1,
                },
            ),
            (
                "gameplay/sky_light_level",
                Entry::AlphaBlendFloat { value: 4.0, alpha },
            ),
            (
                "visual/sky_light_color",
                Entry::AlphaBlendColor([night[0], night[1], night[2], byte_channel(alpha)]),
            ),
            (
                "visual/sky_light_factor",
                Entry::AlphaBlendFloat { value: 0.24, alpha },
            ),
            ("visual/star_brightness", Entry::Override(Value::Float(0.0))),
            (
                "visual/sunrise_sunset_color",
                Entry::Multiply(Value::Argb([tint[0], tint[1], tint[2], 1.0])),
            ),
            (
                "gameplay/bees_stay_in_hive",
                Entry::Override(Value::Bool(true)),
            ),
        ];
        AttributeMap::from_entries(
            entries
                .into_iter()
                .filter_map(|(id, e)| Some((attribute(id)?, e))),
        )
    };
    (
        map((0.6, 0.75), 0.5, 0.6, (0.24, 0.5), 0.3125),
        map((0.24, 0.94), 0.25, 0.3, (0.095, 0.94), 0.527_343_75),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::environment_attributes::attribute;
    use serde_json::json;

    /// 216 samples at the cells' centre blocks; their weights sum to the kernel's 16 per axis.
    #[test]
    fn gaussian_samples_are_the_centre_blocks_of_the_cells() {
        let mut seen = Vec::new();
        let mut total = 0.0;
        gaussian_sample([10.0, 64.0, -8.0], |block, weight| {
            seen.push(block);
            total += weight;
        });
        assert_eq!(seen.len(), 216);
        assert_eq!(seen[0], [2, 54, -18]);
        assert_eq!(seen[1], [2, 58, -18]);
        assert_eq!(seen[6], [6, 54, -18]);
        assert_eq!(seen[215], [22, 74, 2]);
        assert_eq!(total, 4096.0);
    }

    /// The biome layer mixes only what is spatially interpolated; every other attribute,
    /// natural mob spawns included, takes the biome at the position.
    #[test]
    fn only_interpolated_attributes_use_the_mix() {
        let map = |evaporates: bool, end: f32| {
            AttributeMap::parse(&json!({
                "minecraft:gameplay/water_evaporates": evaporates,
                "minecraft:visual/fog_end_distance": end,
            }))
            .unwrap()
        };
        let (here, around) = (map(true, 16.0), map(false, 64.0));
        let mut builder = Builder::default();
        builder.biome_layer([&here, &around]);
        let system = builder.build();
        let mut blend = BiomeBlend::default();
        blend.accumulate(1.0, &around);
        let value = |id: &str, blend| {
            let conditions = Conditions {
                rain: 0.0,
                thunder: 0.0,
                blend,
                biome: Some(&here),
                clock: &|_| 0,
                post_blend: None,
                post_biome: None,
            };
            system.value(attribute(id).unwrap(), &conditions)
        };
        let (evaporates, end) = ("gameplay/water_evaporates", "visual/fog_end_distance");
        assert_eq!(value(evaporates, Some(&blend)), Some(Value::Bool(true)));
        assert_eq!(value(end, Some(&blend)), Some(Value::Float(64.0)));
        assert_eq!(value(end, None), Some(Value::Float(16.0)));
    }
}
