//! Item variants read Position/UV0/Color directly from the entity buffer. The render
//! type owns its samplers. Only the texture views can change within a resource load.
use super::super::Vertex;
use super::bindings::GlobalsBindings;
use super::*;
use crate::mod_pipelines::ItemBindingPlan;
use mod_api::RenderTypeError;
use std::sync::{Arc, Mutex};

#[derive(Default)]
pub(super) struct Items {
    uniforms: Option<[wgpu::Buffer; 2]>,
    types: HashMap<u32, ItemType>,
}

struct ItemType {
    world: Compiled,
    overlay: wgpu::RenderPipeline,
    hand_group: wgpu::BindGroup,
    set1: Option<wgpu::BindGroup>,
    views: Vec<u64>,
    layout: SamplerLayout,
}

impl super::super::Renderer {
    /// Finish resolving the render type while the submitting layer can still be refused.
    pub fn resolve_item_pipeline(
        &self,
        generation: u64,
        render_type: u32,
        slot: u32,
        plan: &ItemBindingPlan<'_>,
        bindings: Option<&ResolvedDrawBindings>,
    ) -> Result<(), RenderTypeError> {
        let pipelines = &self
            .world_primitives
            .as_ref()
            .ok_or(RenderTypeError::Invalid)?
            .pipelines;
        if generation != pipelines.generation {
            return Err(RenderTypeError::Invalid);
        }
        pipelines.resolve_item(
            &self.device,
            self.output.frame.overlay_format,
            render_type,
            slot as usize,
            plan,
            bindings,
        )
    }
}

impl ModPipelines {
    pub(super) fn resolve_item(
        &self,
        device: &wgpu::Device,
        overlay: wgpu::TextureFormat,
        render_type: u32,
        slot: usize,
        plan: &ItemBindingPlan<'_>,
        bindings: Option<&ResolvedDrawBindings>,
    ) -> Result<(), RenderTypeError> {
        let invalid = RenderTypeError::Invalid;
        let mut items = self
            .items
            .get_or_init(Mutex::default)
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let Items { uniforms, types } = &mut *items;
        let views = bindings
            .into_iter()
            .flat_map(|b| &b.entries)
            .map(|entry| match entry {
                ResolvedSet1Entry::Texture { view_id, .. } => *view_id,
                _ => unreachable!("item layout validated at submission"),
            });
        let layout = bindings.map_or(&SamplerLayout::EMPTY, |b| &b.sampler_layout);
        if let Some(item) = types
            .get_mut(&render_type)
            .filter(|item| &item.layout == layout)
        {
            if !views.clone().eq(item.views.iter().copied()) {
                let group = targets::texture_group(
                    device,
                    item.world.set1_layout.as_ref().ok_or(invalid)?,
                    &item.world,
                    bindings.ok_or(invalid)?,
                )
                .ok_or(invalid)?;
                item.set1 = Some(group);
                item.views.clear();
                item.views.extend(views);
            }
            return Ok(());
        }
        let base = compiled_in(&self.pipelines, &self.variants, slot, &SamplerLayout::EMPTY)
            .ok_or(invalid)?;
        let mut source = (*base.source).clone();
        let recipe = Arc::make_mut(&mut source.recipe);
        recipe.oit = None;
        recipe.bind_group_layout.clone_from(&plan.layout);
        let mut attributes = PipelineVertex::ATTRIBUTES;
        attributes[2].offset = std::mem::offset_of!(Vertex, color) as u64;
        source.vertex_layouts = vec![OwnedVertexBufferLayout {
            binding: 0,
            stride: std::mem::size_of::<Vertex>() as u64,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: attributes.to_vec(),
        }];
        let [world_buffer, hand_buffer] = uniforms.get_or_insert_with(|| {
            ["Mod item world uniforms", "Mod item hand uniforms"].map(|label| {
                device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some(label),
                    size: 1024,
                    usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                })
            })
        });
        let globals = GlobalsBindings::new(
            &source.globals_layout,
            &source.recipe.program,
            source.sprite.as_ref().map(|s| &s.0),
            source.sprite_rect.as_ref(),
            &self.sampler,
        );
        source.group = globals.group(device, "Mod item world", world_buffer);
        let hand_group = globals.group(device, "Mod item hand", hand_buffer);
        let source = Arc::new(source);
        let world = self
            .compile(
                device,
                source.clone(),
                &source.fragment_shader,
                &VariantTarget::World,
                layout,
                None,
            )
            .map_err(|_| invalid)?;
        let overlay_linear = super::super::linear_blend::stores_linear(self.linear_light, overlay);
        let same_encoding = overlay_linear == self.linear_light;
        let overlay = if overlay == self.color_format && same_encoding {
            world.pipeline.clone()
        } else {
            // The world module already has the frame's transfer function. Only a
            // post-tonemap gamma overlay needs the original untranslated output.
            let fragment = if same_encoding {
                source.fragment_shader.clone()
            } else {
                gpu_scoped(device, || {
                    device.create_shader_module(wgpu::ShaderModuleDescriptor {
                        label: Some("Item overlay fragment"),
                        source: wgpu::ShaderSource::Naga(std::borrow::Cow::Owned(
                            source.recipe.program.fragment.clone(),
                        )),
                    })
                })
                .map_err(|_| invalid)?
            };
            Self::build_render_pipeline(
                device,
                "Mod item overlay",
                &world.pipeline_layout,
                &source.vertex_shader,
                &fragment,
                &source.vertex_layouts,
                source.recipe.state,
                &source.recipe.color_targets,
                TargetState {
                    color_formats: &[overlay],
                    ..self.target_state(&VariantTarget::World)
                },
            )
            .map_err(|_| invalid)?
        };
        let set1 = match (&world.set1_layout, bindings) {
            (None, None) => None,
            (Some(layout), Some(bindings)) => {
                Some(targets::texture_group(device, layout, &world, bindings).ok_or(invalid)?)
            }
            _ => return Err(invalid),
        };
        types.insert(
            render_type,
            ItemType {
                world,
                overlay,
                hand_group,
                set1,
                views: views.collect(),
                layout: layout.clone(),
            },
        );
        Ok(())
    }

    pub(in crate::gfx) fn has_item_types(&self) -> bool {
        self.items.get().is_some()
    }

    pub(in crate::gfx) fn upload_items(
        &self,
        upload: Upload<'_>,
        blocks: impl FnOnce() -> [u8; 1024],
        projection: Mat4,
    ) {
        if let Some(items) = self.items.get() {
            let items = items.lock().unwrap_or_else(|e| e.into_inner());
            if let Some([world, hand]) = &items.uniforms {
                let mut data = blocks();
                upload(world, &data);
                data[256..320].copy_from_slice(bytemuck::cast_slice(&projection.to_cols_array()));
                upload(hand, &data);
            }
        }
    }

    pub(in crate::gfx) fn bind_item(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        slot: u32,
        hand: bool,
        overlay: bool,
    ) {
        let items = self
            .items
            .get()
            .expect("resolved item types")
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let item = &items.types[&slot];
        pass.set_pipeline(if overlay {
            &item.overlay
        } else {
            &item.world.pipeline
        });
        pass.set_bind_group(
            0,
            if hand {
                &item.hand_group
            } else {
                &item.world.source.group
            },
            &[],
        );
        if let Some(group) = &item.set1 {
            pass.set_bind_group(1, group, &[]);
        }
    }
}
