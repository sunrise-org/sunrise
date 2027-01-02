# Special items draw with their registered pipeline in the world

A `SpecialModelRenderType::Custom` layer naming a mod pipeline now draws in place on dropped
items, frames, displays and both hands. Use `PositionTexColor` quads with a depth state and one
colour target. Supply each set-1 image sampler by name in `RenderSetup.textures`, except for
`Sampler1` and `Sampler2`, which take the overlay and lightmap when enabled. A pipeline sprite
still owns its set-0 `Sampler0`.

Submission refuses incompatible bindings, world depth, per-draw uniforms, GUI slots, shader
packs and translucent layers under Improved Transparency with `RenderTypeError::Invalid`.
Use a built-in pipeline to keep the engine item shader in those contexts.
