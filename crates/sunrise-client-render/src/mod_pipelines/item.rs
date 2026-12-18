//! The item pass supplies one quad stream, one colour target and a depth attachment.
//! Vanilla 26.3 RenderSetup.prepareTextures adds the two engine samplers by name.
use super::*;
use mod_api::{BindingKind, DrawBindings, Sampler, SamplerAddress, SamplerFilter, TextureSource};

/// Exact sampler states and inputs in set-1 declaration order. Set 0 is fixed by the pipeline.
pub struct ItemBindingPlan<'a> {
    pub layout: mod_api::BindGroupLayout,
    pub bindings: DrawBindings<'a>,
    pub overlay_slot: Option<usize>,
}

/// The host resolves ordinary draws and item plans through the same texture checks.
pub enum BindingInputs<'a> {
    Draw(&'a mod_api::BindGroupLayout, &'a DrawBindings<'a>),
    Item(&'a ItemBindingPlan<'a>),
}

impl Built {
    /// Plan special item inputs before admitting the layer.
    pub fn item_bindings<'a>(
        &'a self,
        setup: &'a RenderSetup,
        gui: bool,
        oit: bool,
        shader_pack: bool,
    ) -> Result<ItemBindingPlan<'a>, RenderTypeError> {
        let invalid = RenderTypeError::Invalid;
        if gui
            || shader_pack
            || (oit && setup.sort_on_upload && !setup.force_solid_model_phase)
            || !self.uses_default_vertex_format
            || self.state.topology != PrimitiveTopology::Quads
            || self.state.depth_stencil.is_none()
            || !matches!(self.color_targets.as_slice(), [Some(_)])
            || self.push_constant_size != 0
        {
            return Err(invalid);
        }
        let mut remaining =
            setup.textures.len() + usize::from(setup.use_overlay) + usize::from(setup.use_lightmap);
        // A sprite pipeline already binds the atlas and sprite rectangle in set 0.
        if let Some(sprite) = &self.texture
            && let Some(tex) = setup.textures.iter().find(|t| t.name == "Sampler0")
        {
            let RenderTypeTextureSource::AtlasSprite(id) = &tex.source else {
                return Err(invalid);
            };
            if load_texture(&PipelineTexture::Sprite(id.clone())).as_ref() != Ok(sprite) {
                return Err(invalid);
            }
            remaining -= 1;
        }
        let mut layout = self.bind_group_layout.clone();
        if remaining != layout.entries.len() {
            return Err(invalid);
        }
        let mut bindings = DrawBindings::new();
        let mut overlay_slot = None;
        let engine = Sampler::new(SamplerFilter::Linear, SamplerAddress::ClampToEdge);
        for (slot, entry) in layout.entries.iter_mut().enumerate() {
            let BindingKind::CombinedImageSampler { sampler } = &mut entry.kind else {
                return Err(invalid);
            };
            *sampler = engine;
            let source = match entry.name.as_str() {
                "Sampler1" if setup.use_overlay => {
                    overlay_slot = Some(slot);
                    continue;
                }
                "Sampler2" if setup.use_lightmap => TextureSource::Lightmap,
                name => {
                    let tex = setup
                        .textures
                        .iter()
                        .find(|t| t.name == name)
                        .ok_or(invalid)?;
                    // The entity pass attaches world depth, so sampling it aliases the attachment.
                    if matches!(tex.source, RenderTypeTextureSource::WorldDepth) {
                        return Err(invalid);
                    }
                    *sampler = Sampler::new(tex.filter, tex.address);
                    tex.source.as_borrowed()
                }
            };
            bindings = bindings.texture(&self.bind_group_layout.entries[slot].name, source);
        }
        Ok(ItemBindingPlan {
            layout,
            bindings,
            overlay_slot,
        })
    }
}
