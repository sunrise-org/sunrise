//! The item pass supplies one quad stream, one colour target and a depth attachment.
//! Vanilla 26.3 RenderSetup.prepareTextures adds the two engine samplers by name.
use super::*;
use mod_api::{BindingKind, DrawBindings, TextureSource};

impl Built {
    /// Resolve a special item's named set-1 inputs before admitting the layer. The host
    /// resolves the texture views against this load, including the engine-only overlay.
    pub fn item_bindings<T>(
        &self,
        setup: &RenderSetup,
        gui: bool,
        oit: bool,
        shader_pack: bool,
        resolve: impl FnOnce(&DrawBindings<'_>, bool) -> Result<T, mod_api::PipelineDrawError>,
    ) -> Result<T, RenderTypeError> {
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
        let layout = &self.bind_group_layout.entries;
        if layout.len()
            != setup.textures.len()
                + usize::from(setup.use_lightmap)
                + usize::from(setup.use_overlay)
        {
            return Err(invalid);
        }
        let mut bindings = DrawBindings::new();
        for entry in layout {
            if !matches!(entry.kind, BindingKind::CombinedImageSampler { .. }) {
                return Err(invalid);
            }
            let source = match entry.name.as_str() {
                "Sampler1" if setup.use_overlay => continue,
                "Sampler2" if setup.use_lightmap => TextureSource::Lightmap,
                "Sampler1" | "Sampler2" => return Err(invalid),
                name => {
                    let binding = setup
                        .textures
                        .iter()
                        .find(|t| t.name == name)
                        .ok_or(invalid)?;
                    // The entity pass always attaches world depth. Sampling it in that
                    // same pass would alias the attachment, even for a read-only pipeline.
                    match &binding.source {
                        RenderTypeTextureSource::WorldDepth => return Err(invalid),
                        RenderTypeTextureSource::Lightmap if !setup.use_lightmap => {
                            return Err(invalid);
                        }
                        source => source.as_borrowed(),
                    }
                }
            };
            bindings = bindings.texture(&entry.name, source);
        }
        resolve(&bindings, setup.use_overlay).map_err(|_| invalid)
    }
}
