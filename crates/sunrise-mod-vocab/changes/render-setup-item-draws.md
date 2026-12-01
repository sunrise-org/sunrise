# Custom render types' lightmap, outline and glint settings in item draws

A custom `RenderSetup` submitted through `SpecialModelSubmitOptions::with_render_type(SpecialModelRenderType::Custom(..))` now applies three more of its settings to the item quads, as vanilla 26.3's `RenderType.draw` and `OutlineBufferSource.getBuffer` do (part of #5786). No signature changed.

- `use_lightmap`: a render type with `use_lightmap(false)` skips sampling the lightmap, so its quads stay unlit in the world and never sample the lightmap in the GUI, whatever `packed_light` says.
- `outline`: a glowing dropped item or item display outlines an `OutlineProperty::IsOutline` layer, which is drawn only into the outline and never as colour, and an `OutlineProperty::AffectsOutline` layer whose named texture binding (`Sampler0` unless named) names the atlas sprite used by every quad in the layer. The outline is masked by the item atlas at the quads' untransformed UVs, so an atlas-sprite binding works when every quad in the layer uses that sprite. A layer whose mask names a different sprite or another texture draws no outline until render type texture bindings are wired (#5992). An `OutlineProperty::None` layer, or an `AffectsOutline` layer without its binding, adds nothing.
- `texture_transform`: `Offset` moves the atlas UVs. `Glint`, `EntityGlint`, `ArmorEntityGlint`, and any other transform the item renderer does not draw refuse the layer when it is submitted (until render type texture bindings allow transforming the layer's own material, #5992).

`RenderSetup::new` keeps vanilla's builder defaults, `use_lightmap` false and `outline` `None`. A custom render type that set neither is now unlit and does not glow. Call `.use_lightmap(true)` for quads lit by the world, and `.outline(OutlineProperty::AffectsOutline { texture: None })` with a `Sampler0` atlas-sprite binding for a layer that should glow.

`RenderSetup.pipeline` naming a mod pipeline is still not used by item draws (#5992).
