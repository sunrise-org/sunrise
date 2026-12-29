# Order-independent pipelines read `Bins0` and `Bins1`

Vanilla 26.4 replaces the wavelet coefficients of order-independent transparency with depth bins, and the variants the engine compiles for an `order_independent` pipeline follow (#8185). A shader that only calls `executeAlphaOnlyPhase` and `sampleColorForAccumulation` from `<minecraft:oit.glsl>` needs no change.

- The samplers `Coeff0` and `Coeff1` are now `Bins0` and `Bins1`. `VANILLA_BIND_GROUP_LAYOUT_NAMES` reserves the new names, so a mod-declared binding called `Bins0` or `Bins1` is refused; the old names are free.
- The defines `OIT_WAVELET_RANK`, `OIT_COEFF_COUNT` and `OIT_COEFF_ATTACHMENT_COUNT` are gone. `OIT_NUMBER_OF_DEPTH_BINS` (8) and `OIT_TRANSMITTANCE_TARGET_COUNT` (2) are set instead.
- `sampleColorForAccumulation` also takes the fragment's depth as an optional second argument.

## Migration

Rename the samplers in a shader that reads them itself, and rename any of its own bindings called `Bins0` or `Bins1`. The bins do not hold what the coefficients held, so take the transmittance from vanilla's include rather than from the old decoding.
