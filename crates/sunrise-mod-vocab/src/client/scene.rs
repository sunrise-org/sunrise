//! Owned drawing data for a screen scene, separate from live world entities.

use crate::{
    BlockState, Compound, Identifier, ItemStack, ResidentBlockEntityReadOnly,
    item::containers::ModBlockEntityFields,
};

/// A block entity's type, block state and public fields supplied to a screen's drawing Part, or
/// to [`BlockEntityDrawContext::block_entity`](crate::BlockEntityDrawContext::block_entity) to
/// draw it where a block entity is carried (a moving structure's chest, sign or machine).
/// This is not a live entity: internal cache and revision identities never cross the API.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
#[derive(sunrise_mod_api_macros::Wire)]
pub struct SceneBlockEntity {
    /// The immutable type id of the temporary drawing entity.
    pub id: Identifier,
    /// The state of the block the entity belongs to (`BlockEntity.getBlockState`): a vanilla
    /// renderer reads its facing, colour and variant from it, and a mod's Part gets it as the
    /// `state` of its submit.
    pub state: BlockState,
    /// Saved fields, item slots and menu data, in their existing public form.
    pub fields: ModBlockEntityFields,
}

impl SceneBlockEntity {
    /// Describe an entity to draw without retaining a world entity or its cache identity.
    pub fn new(id: Identifier, state: BlockState, fields: ModBlockEntityFields) -> Self {
        Self { id, state, fields }
    }
}

/// Why [`BlockEntityDrawContext::block_entity`](crate::BlockEntityDrawContext::block_entity)
/// drew nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
#[derive(sunrise_mod_api_macros::Wire)]
pub enum BlockEntityDrawRefusal {
    /// The call came from inside another `block_entity` draw. One level is allowed: input a mod
    /// controls must never recurse without end, and a carried block entity is drawn from an
    /// entity renderer, not from inside another block entity's draw.
    Nested,
}

impl ResidentBlockEntityReadOnly for SceneBlockEntity {
    fn id(&self) -> &str {
        self.id.as_str()
    }
    fn data_slots(&self) -> &[i32] {
        &self.fields.data
    }
    fn nbt(&self) -> &Compound {
        &self.fields.nbt
    }
    fn item_slots(&self) -> usize {
        self.fields.items.len()
    }
    fn item_slot(&self, slot: u32) -> Option<(&str, u32)> {
        let stack = self.fields.items.get(slot as usize)?.as_ref()?;
        Some((
            crate::content::registry_keys::item_id(stack.item())?,
            stack.count(),
        ))
    }
    fn copy_item_slot(&self, slot: u32) -> Option<ItemStack> {
        self.fields.items.get(slot as usize)?.clone()
    }
}

/// One block of a scene a mod draws in a screen: its local position and state, and the
/// optional mod block entity drawn by its Part as in the world.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
#[derive(sunrise_mod_api_macros::Wire)]
pub struct SceneBlock {
    /// Position in the scene, independent of the world's blocks. A face whose neighbour lies
    /// outside the `i32` coordinate range is not occluded by a scene block.
    pub pos: [i32; 3],
    /// Owned block state, including properties, whose baked model is drawn.
    /// An invalid or unavailable state refuses the entire scene before drawing.
    pub state: BlockState,
    /// Optional owned block entity drawing data.
    pub entity: Option<SceneBlockEntity>,
}

impl SceneBlock {
    /// Describe one scene-local block and optional entity.
    pub fn new(pos: [i32; 3], state: BlockState, entity: Option<SceneBlockEntity>) -> Self {
        Self { pos, state, entity }
    }
}

/// How a scene is seen: its center, vertical rotation and top tilt in degrees, and
/// the number of GUI pixels a block spans.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
#[derive(sunrise_mod_api_macros::Wire)]
pub struct SceneView {
    /// Scene point placed at the GUI rectangle's center, in blocks.
    pub center: [f32; 3],
    /// Counterclockwise rotation seen from above, in degrees.
    pub yaw: f32,
    /// Tilt of the scene's top toward the viewer, in degrees.
    pub pitch: f32,
    /// GUI pixels per block; a nonpositive or nonfinite scale draws nothing.
    pub scale: f32,
}

impl SceneView {
    /// Set the scene's camera using the same units as its public fields.
    pub fn new(center: [f32; 3], yaw: f32, pitch: f32, scale: f32) -> Self {
        Self {
            center,
            yaw,
            pitch,
            scale,
        }
    }
}

/// An entity standing in a scene: the same description `DrawContext::entity` draws (a
/// new living entity of a type, with optional saved data, or an entity of the client's
/// level), prepared and drawn by the same path (its type's renderer and the mods'
/// layers, full bright, made for drawing only), placed at `pos` in the scene's own
/// coordinates and turned as the fields say.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
#[derive(sunrise_mod_api_macros::Wire)]
pub struct SceneEntity {
    /// Which entity, as `DrawContext::entity` takes it.
    pub entity: crate::GuiEntity,
    /// Its feet, in the scene's blocks (a block at `[0, 0, 0]` spans 0 to 1).
    pub pos: [f64; 3],
    /// Body yaw in degrees, as an entity's: 0 faces south (+z), 90 west.
    pub yaw: f32,
    /// Head yaw in degrees, in the same frame as `yaw`.
    pub head_yaw: f32,
    /// Head pitch in degrees: positive looks down.
    pub head_pitch: f32,
}

impl SceneEntity {
    /// `entity` at `pos`, facing south with its head straight.
    pub fn new(entity: crate::GuiEntity, pos: [f64; 3]) -> Self {
        Self {
            entity,
            pos,
            yaw: 0.0,
            head_yaw: 0.0,
            head_pitch: 0.0,
        }
    }
    /// The same entity turned: body yaw, head yaw and head pitch in degrees.
    pub fn turned(mut self, yaw: f32, head_yaw: f32, head_pitch: f32) -> Self {
        (self.yaw, self.head_yaw, self.head_pitch) = (yaw, head_yaw, head_pitch);
        self
    }
}

/// A particle a mod adds to a scene, as `ClientLevel.addParticle` adds one to a level, at
/// the scene's coordinates. It is added when the scene's clock next advances.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
// no wire: scene-local requests can contain erased particle options.
pub struct SceneParticle {
    /// The particle and its parameters, as `add_particle` takes them.
    pub options: crate::ParticleOptions,
    /// Where it starts, in the scene's blocks.
    pub pos: [f64; 3],
    /// Its velocity in blocks a tick (or the provider's own input, as `add_particle`'s).
    pub velocity: [f64; 3],
}

impl SceneParticle {
    /// Particle `options` at `pos` moving at `velocity`.
    pub fn new(options: crate::ParticleOptions, pos: [f64; 3], velocity: [f64; 3]) -> Self {
        Self {
            options,
            pos,
            velocity,
        }
    }
}

/// A line a mod draws in a scene, in the scene's own 3D coordinates: the
/// in-world annotations GuideME and AE2 annotate their guide structures with.
/// It is drawn as a screen-space quad `width` GUI pixels across, depth-tested
/// against the scene's blocks, block entities, entities and particles, so a line
/// behind a block is occluded by it. With [`always_on_top`](Self::always_on_top)
/// it is drawn over the scene instead (an X-ray highlight), still clipped to the
/// scene's box. A line whose ends project to the same point (zero length, or
/// along the view axis) draws nothing.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
#[derive(sunrise_mod_api_macros::Wire)]
pub struct SceneLine {
    /// One end, in the scene's blocks (a block at `[0, 0, 0]` spans 0 to 1).
    pub from: [f32; 3],
    /// The other end, in the same coordinates.
    pub to: [f32; 3],
    /// The line's colour, `0xAARRGGBB` as [`DrawContext::fill`](crate::DrawContext::fill)
    /// takes it. A translucent line blends with what it is drawn over.
    pub argb: u32,
    /// Its width in GUI pixels; a nonpositive or nonfinite width refuses the
    /// whole scene with [`SceneError::BadLine`].
    pub width: f32,
    /// Draw it over the scene rather than depth-tested against it.
    pub always_on_top: bool,
}

impl SceneLine {
    /// A line `from` to `to` `width` GUI pixels across, `argb`, depth-tested
    /// against the scene. Add [`always_on_top`](Self::always_on_top) to draw it
    /// over the scene instead.
    pub fn new(from: [f32; 3], to: [f32; 3], argb: u32, width: f32) -> Self {
        Self {
            from,
            to,
            argb,
            width,
            always_on_top: false,
        }
    }
    /// The same line drawn over the scene (an X-ray highlight) when `on`.
    pub fn always_on_top(mut self, on: bool) -> Self {
        self.always_on_top = on;
        self
    }
}

/// A box a mod draws in a scene, in the scene's own 3D coordinates: GuideME's
/// `InWorldBoxAnnotation`. A filled box draws its six faces flat in `argb`
/// (translucent faces show the scene through), depth-tested against the scene
/// unless [`always_on_top`](Self::always_on_top); an outline box draws the twelve
/// edges as [`SceneLine`]s `width` GUI pixels across, depth-tested the same way.
/// `min` is any corner and `max` lies at or beyond it on every axis (a box whose
/// `min` lies beyond its `max` on an axis refuses the whole scene with
/// [`SceneError::BadBox`]).
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
#[derive(sunrise_mod_api_macros::Wire)]
pub struct SceneBox {
    /// One corner, in the scene's blocks (a block at `[0, 0, 0]` spans 0 to 1).
    pub min: [f32; 3],
    /// The opposite corner, at or beyond `min` on every axis.
    pub max: [f32; 3],
    /// The box's colour, `0xAARRGGBB` as [`DrawContext::fill`](crate::DrawContext::fill)
    /// takes it. A translucent box blends with what it is drawn over.
    pub argb: u32,
    /// Whether the box is a wireframe of twelve edges rather than six filled faces.
    pub outline: bool,
    /// The edges' width in GUI pixels when `outline`, ignored when filled; a
    /// nonpositive or nonfinite width refuses the whole scene with
    /// [`SceneError::BadBox`].
    pub width: f32,
    /// Draw the box over the scene rather than depth-tested against it.
    pub always_on_top: bool,
}

impl SceneBox {
    /// A box `min` to `max` with its six faces filled in `argb`, depth-tested
    /// against the scene. Add [`always_on_top`](Self::always_on_top) to draw it
    /// over the scene instead.
    pub fn filled(min: [f32; 3], max: [f32; 3], argb: u32) -> Self {
        Self {
            min,
            max,
            argb,
            outline: false,
            width: 1.0,
            always_on_top: false,
        }
    }
    /// The same box as a wireframe of twelve edges `width` GUI pixels across.
    pub fn outline(min: [f32; 3], max: [f32; 3], argb: u32, width: f32) -> Self {
        Self {
            min,
            max,
            argb,
            outline: true,
            width,
            always_on_top: false,
        }
    }
    /// The same box drawn over the scene (an X-ray highlight) when `on`.
    pub fn always_on_top(mut self, on: bool) -> Self {
        self.always_on_top = on;
        self
    }
}

/// A scene's own clock. The scene keeps its live particles from one draw to the next
/// under `id` and the calling mod (one id per scene a mod's screens show; two mods'
/// id 1 are two scenes). When `tick` is ahead of the tick the scene last ran, it runs
/// the ticks in between: the blocks' animate ticks when `animate_blocks` is set
/// ([`SCENE_ANIMATE_PICKS`] picks a tick among the scene's own blocks), then the
/// particles'. A jump of more than [`SCENE_CATCH_UP`] ticks (a page resumed) starts the
/// scene over from no particles and runs only the last [`SCENE_CATCH_UP`] ticks. The
/// same tick again is a paused scene: nothing is added and nothing moves. A tick behind
/// the last one, or a scene whose blocks or entities changed, starts the scene over with
/// no particles. Each tick's randomness is seeded from `id` and the tick, so the same
/// ticks give the same picture.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
#[derive(sunrise_mod_api_macros::Wire)]
pub struct SceneClock {
    /// Which of the calling mod's scenes this is; a screen showing two gives them two ids.
    pub id: u32,
    /// The scene's tick: the mod's own count, 20 a second for a scene that keeps time.
    pub tick: u64,
    /// How far into the next tick this frame is, 0 to 1, for smooth motion.
    pub partial: f32,
    /// Whether the blocks run their animate ticks (`Block.animateTick`: flames,
    /// smoke, drips) as the client runs them for blocks around the player.
    pub animate_blocks: bool,
}

impl SceneClock {
    /// Scene `id` at `tick`, `partial` into the next tick, with the blocks' animate ticks.
    pub fn new(id: u32, tick: u64, partial: f32) -> Self {
        Self {
            id,
            tick,
            partial,
            animate_blocks: true,
        }
    }
    /// The same clock with the blocks' animate ticks on or off.
    pub fn animate_blocks(mut self, on: bool) -> Self {
        self.animate_blocks = on;
        self
    }
}

/// The most ticks one draw runs to catch a scene's clock up; a longer jump starts over.
pub const SCENE_CATCH_UP: u64 = 20;
/// The animate-tick picks a tick makes among a scene's own blocks (vanilla makes 667
/// pairs around the player for a 16-block radius; a scene is a few blocks).
pub const SCENE_ANIMATE_PICKS: u32 = 64;
/// The most blocks one scene takes ([`SceneError::TooManyBlocks`]).
pub const SCENE_MAX_BLOCKS: usize = 4096;
/// The most entities one scene takes ([`SceneError::TooManyEntities`]).
pub const SCENE_MAX_ENTITIES: usize = 16;
/// The most lines one scene takes ([`SceneError::TooManyLines`]).
pub const SCENE_MAX_LINES: usize = 4096;
/// The most boxes one scene takes ([`SceneError::TooManyBoxes`]).
pub const SCENE_MAX_BOXES: usize = 4096;
/// The most live particles one scene holds, the blocks' own emissions and the mod's
/// together: past it no new particle is added, and more than this many to add at once
/// is [`SceneError::TooManyParticles`].
pub const SCENE_MAX_PARTICLES: usize = 512;
/// The most scenes with entities or particles that animate in one frame
/// ([`SceneError::TooManyScenes`]).
pub const SCENE_MAX_ANIMATING: usize = 4;

/// A scene `DrawContext::draw_scene` draws: its blocks, the lines and boxes a mod
/// annotates it with in the same coordinates, and optionally the entities standing
/// in it, the particles the mod adds and the clock that ticks them. A scene of
/// blocks, lines and boxes alone (no entities, no particles, and no clock or one
/// with `animate_blocks` off) keeps no state and reads no clock. Keep one and change
/// its clock each frame.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
// no wire: scene-local requests can contain erased particle options.
pub struct Scene {
    /// The blocks.
    pub blocks: Vec<SceneBlock>,
    /// Lines drawn in the scene's coordinates, depth-tested against it.
    pub lines: Vec<SceneLine>,
    /// Boxes drawn in the scene's coordinates, depth-tested against it.
    pub boxes: Vec<SceneBox>,
    /// Entities standing in the scene; they need a clock.
    pub entities: Vec<SceneEntity>,
    /// Particles to add at the clock's next tick; they need a clock.
    pub particles: Vec<SceneParticle>,
    /// The scene's clock, for a scene that lives.
    pub clock: Option<SceneClock>,
}

impl Scene {
    /// A scene of `blocks` alone: no lines, boxes, entities, particles or clock.
    pub fn new(blocks: Vec<SceneBlock>) -> Self {
        Self {
            blocks,
            lines: Vec::new(),
            boxes: Vec::new(),
            entities: Vec::new(),
            particles: Vec::new(),
            clock: None,
        }
    }
    /// The same scene on `clock`.
    pub fn with_clock(mut self, clock: SceneClock) -> Self {
        self.clock = Some(clock);
        self
    }
    /// The same scene with `lines` drawn in it.
    pub fn with_lines(mut self, lines: Vec<SceneLine>) -> Self {
        self.lines = lines;
        self
    }
    /// The same scene with `boxes` drawn in it.
    pub fn with_boxes(mut self, boxes: Vec<SceneBox>) -> Self {
        self.boxes = boxes;
        self
    }
    /// The same scene with `entities` standing in it.
    pub fn with_entities(mut self, entities: Vec<SceneEntity>) -> Self {
        self.entities = entities;
        self
    }
    /// The same scene with `particles` to add.
    pub fn with_particles(mut self, particles: Vec<SceneParticle>) -> Self {
        self.particles = particles;
        self
    }
}

/// Why `draw_scene` refused a scene. Nothing of a refused scene is drawn, except for
/// [`TooManyScenes`](Self::TooManyScenes), which draws the blocks and the scene's last
/// state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
#[derive(sunrise_mod_api_macros::Wire)]
pub enum SceneError {
    /// Not a client's drawing (a server, or no game window).
    Unavailable,
    /// The view or box is not finite, its scale isn't above 0, or the scene seen through
    /// it would not stay in finite GUI coordinates.
    BadView,
    /// More than [`SCENE_MAX_BLOCKS`] blocks.
    TooManyBlocks,
    /// More than [`SCENE_MAX_ENTITIES`] entities.
    TooManyEntities,
    /// More than [`SCENE_MAX_PARTICLES`] particles to add at once.
    TooManyParticles,
    /// More than [`SCENE_MAX_LINES`] lines.
    TooManyLines,
    /// More than [`SCENE_MAX_BOXES`] boxes.
    TooManyBoxes,
    /// [`SCENE_MAX_ANIMATING`] other scenes already animated this frame: this one drew its
    /// blocks and its last state, and its clock did not advance.
    TooManyScenes,
    /// A block state this game doesn't have.
    BadBlock {
        /// The block's index in `blocks`.
        index: u32,
    },
    /// No living entity type has the entity's id, as `DrawContext::entity` refuses it.
    UnknownType {
        /// The entity's index in `entities`.
        index: u32,
    },
    /// The entity's data names another type or doesn't load, as `DrawContext::entity`
    /// refuses it.
    BadData {
        /// The entity's index in `entities`.
        index: u32,
    },
    /// The entity's handle names no living entity of the client's level, as
    /// `DrawContext::entity` refuses it.
    NoEntity {
        /// The entity's index in `entities`.
        index: u32,
    },
    /// An entity's position or turn isn't finite, or lies more than 30 million blocks out.
    BadEntity {
        /// The entity's index in `entities`.
        index: u32,
    },
    /// A particle's options, position or velocity aren't finite, or name a stack.
    BadParticle {
        /// The particle's index in `particles`.
        index: u32,
    },
    /// A line's endpoints or width aren't finite, or its width isn't positive.
    BadLine {
        /// The line's index in `lines`.
        index: u32,
    },
    /// A box's corners or width aren't finite, its width isn't positive, or its
    /// `min` lies beyond its `max` on an axis.
    BadBox {
        /// The box's index in `boxes`.
        index: u32,
    },
    /// The clock's `partial` isn't finite.
    BadClock,
    /// Entities or particles without a clock.
    NoClock,
}
