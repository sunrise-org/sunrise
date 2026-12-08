use mod_api::{Billboard, TextAlignment};
use sunrise_core::nbt::Tag;
use sunrise_game_data::nbt_path::int_value;
use sunrise_sim::{
    entity_nbt,
    save::{float, number, text},
    store::{
        classes_generated::{DisplayC, DisplaySlots, TextDisplayC, TextDisplaySlots},
        entity_store::DisplayBody,
        key::EntityKey,
        occupant::ServerOccupant,
        synced::types::SlotComponent,
    },
};

pub(in crate::game) const SHADOW: i8 = 1;
pub(in crate::game) const SEE_THROUGH: i8 = 2;
pub(in crate::game) const DEFAULT_BACKGROUND: i8 = 4;
pub(in crate::game) const ALIGN_LEFT: i8 = 8;
pub(in crate::game) const ALIGN_RIGHT: i8 = 16;

/// The keys every display's synced slots own in its save.
const DISPLAY_KEYS: [&str; 12] = [
    "transformation",
    "billboard",
    "brightness",
    "start_interpolation",
    "interpolation_duration",
    "teleport_duration",
    "view_range",
    "shadow_radius",
    "shadow_strength",
    "width",
    "height",
    "glow_color_override",
];

/// The keys a text display's own synced slots own in its save.
const TEXT_KEYS: [&str; 8] = [
    "text",
    "line_width",
    "background",
    "text_opacity",
    "shadow",
    "see_through",
    "default_background",
    "alignment",
];

/// `Display.readAdditionalSaveData`'s synced values, decoded before the entity holds them.
#[derive(Clone, Debug)]
pub struct DisplayNbt {
    pub display: DisplaySlots,
    pub text: Option<TextDisplaySlots>,
}

/// `ExtraCodecs.MATRIX4F` or the decomposed `Transformation` codec: translation, left rotation, scale, right rotation.
fn transformation(tag: &Tag) -> Option<([f32; 3], [f32; 4], [f32; 3], [f32; 4])> {
    use sunrise_assets::math::{
        Mat4, normalize_quaternion, quaternion_from_axis_angle, svd_decompose,
    };
    let list = |tag: Option<&Tag>| -> Option<Vec<f32>> {
        match tag? {
            Tag::List(l) => l.iter().map(|v| float(Some(v)).map(|v| v as f32)).collect(),
            _ => None,
        }
    };
    if let Some(values) = list(Some(tag)) {
        let values: [f32; 16] = values.try_into().ok()?;
        return Some(svd_decompose(&Mat4::from_row_major(values)));
    }
    let vector = |key: &str| -> Option<[f32; 3]> { list(tag.get(key))?.try_into().ok() };
    // `ExtraCodecs.QUATERNIONF`: four normalized components, or `new Quaternionf(AxisAngle4f)`.
    let rotation = |key: &str| -> Option<[f32; 4]> {
        let value = tag.get(key)?;
        if let Some(q) = list(Some(value)) {
            return Some(normalize_quaternion(q.try_into().ok()?));
        }
        let angle = float(value.get("angle"))? as f32;
        let axis: [f32; 3] = list(value.get("axis"))?.try_into().ok()?;
        Some(quaternion_from_axis_angle(angle, axis))
    };
    Some((
        vector("translation")?,
        rotation("left_rotation")?,
        vector("scale")?,
        rotation("right_rotation")?,
    ))
}

/// `TextDisplay.readAdditionalSaveData` onto the default text slots.
fn read_text_slots(tag: &Tag) -> TextDisplaySlots {
    let int = |key, default| tag.get(key).and_then(int_value).unwrap_or(default);
    let mut slots = DisplayBody::with_text()
        .text()
        .cloned()
        .expect("a text display body holds text slots");
    if let Some(component) = tag.get("text").filter(|component| match component {
        Tag::String(_) => true,
        Tag::Compound(fields) => !fields.is_empty(),
        Tag::List(items) => !items.is_empty(),
        _ => false,
    }) {
        slots.data_text_id = SlotComponent(component.clone());
    }
    slots.data_line_width_id = int("line_width", slots.data_line_width_id);
    slots.data_background_color_id = int("background", slots.data_background_color_id);
    slots.data_text_opacity_id = int("text_opacity", i32::from(slots.data_text_opacity_id)) as i8;
    let flag = |key, bit| if entity_nbt::flag(tag, key) { bit } else { 0 };
    let align = match text(tag.get("alignment")).as_deref() {
        Some("left") => ALIGN_LEFT,
        Some("right") => ALIGN_RIGHT,
        _ => 0,
    };
    slots.data_style_flags_id = flag("shadow", SHADOW)
        | flag("see_through", SEE_THROUGH)
        | flag("default_background", DEFAULT_BACKGROUND)
        | align;
    slots
}

/// `Display.readAdditionalSaveData` onto the default display slots.
fn read_display_slots(tag: &Tag) -> DisplaySlots {
    let int = |key, default| tag.get(key).and_then(int_value).unwrap_or(default);
    let real = |key, default| float(tag.get(key)).map_or(default, |v| v as f32);
    let mut slots = DisplayBody::new().display().clone();
    if let Some((translation, left_rotation, scale, right_rotation)) =
        tag.get("transformation").and_then(transformation)
    {
        slots.data_translation_id = translation;
        slots.data_left_rotation_id = left_rotation;
        slots.data_scale_id = scale;
        slots.data_right_rotation_id = right_rotation;
    }
    if let Some(billboard) = text(tag.get("billboard"))
        .as_deref()
        .and_then(Billboard::from_name)
    {
        slots.data_billboard_render_constraints_id = billboard as i8;
    }
    let brightness = tag.get("brightness").and_then(|value| {
        let light = |key| {
            // The brightness codec truncates floating-point NBT before checking its range.
            let value = value.get(key)?;
            let light = match value {
                Tag::Float(_) | Tag::Double(_) => float(Some(value))? as i32,
                _ => number(Some(value))? as i32,
            };
            (0..=15).contains(&light).then_some(light)
        };
        Some((light("block")? << 4) | (light("sky")? << 20))
    });
    slots.data_brightness_override_id = brightness.unwrap_or(-1);
    slots.data_transformation_interpolation_start_delta_ticks_id = int(
        "start_interpolation",
        slots.data_transformation_interpolation_start_delta_ticks_id,
    );
    slots.data_transformation_interpolation_duration_id = int(
        "interpolation_duration",
        slots.data_transformation_interpolation_duration_id,
    );
    // `Display.readAdditionalSaveData` clamps the loaded position/rotation duration.
    slots.data_pos_rot_interpolation_duration_id = int(
        "teleport_duration",
        slots.data_pos_rot_interpolation_duration_id,
    )
    .clamp(0, 59);
    slots.data_view_range_id = real("view_range", slots.data_view_range_id);
    slots.data_shadow_radius_id = real("shadow_radius", slots.data_shadow_radius_id);
    slots.data_shadow_strength_id = real("shadow_strength", slots.data_shadow_strength_id);
    slots.data_width_id = real("width", slots.data_width_id);
    slots.data_height_id = real("height", slots.data_height_id);
    slots.data_glow_color_override_id =
        int("glow_color_override", slots.data_glow_color_override_id);
    slots
}

/// `TextDisplay`'s saved fields read as its synced slots.
pub fn read_text_display_nbt(tag: &Tag) -> DisplayNbt {
    DisplayNbt {
        display: read_display_slots(tag),
        text: Some(read_text_slots(tag)),
    }
}

impl crate::game::ServerGame<'_> {
    /// `Display.readAdditionalSaveData` for the three display kinds; block and item contents stay in the raw save.
    pub fn read_display_nbt(&self, kind: &str, tag: &Tag) -> Option<DisplayNbt> {
        match kind {
            "minecraft:text_display" => Some(read_text_display_nbt(tag)),
            "minecraft:block_display" | "minecraft:item_display" => Some(DisplayNbt {
                display: read_display_slots(tag),
                text: None,
            }),
            _ => None,
        }
    }

    /// Writes a loaded display's saved values into the synced slots of the entity at `key`.
    pub(in crate::game) fn apply_display_nbt(
        &mut self,
        lp: &mut crate::game::server_side::ServerTurn,
        key: EntityKey,
        loaded: &DisplayNbt,
    ) {
        let mut edit = self.edit_server(lp);
        let Some(mut synced) = edit.synced(ServerOccupant::Entity(key)) else {
            return;
        };
        if let Some(mut view) = synced.view::<DisplayC>() {
            let d = &loaded.display;
            view.set_forced(
                DisplayC::DATA_TRANSFORMATION_INTERPOLATION_START_DELTA_TICKS_ID,
                d.data_transformation_interpolation_start_delta_ticks_id,
            );
            view.set(
                DisplayC::DATA_TRANSFORMATION_INTERPOLATION_DURATION_ID,
                d.data_transformation_interpolation_duration_id,
            );
            view.set(
                DisplayC::DATA_POS_ROT_INTERPOLATION_DURATION_ID,
                d.data_pos_rot_interpolation_duration_id,
            );
            view.set(DisplayC::DATA_TRANSLATION_ID, d.data_translation_id);
            view.set(DisplayC::DATA_SCALE_ID, d.data_scale_id);
            view.set(DisplayC::DATA_LEFT_ROTATION_ID, d.data_left_rotation_id);
            view.set(DisplayC::DATA_RIGHT_ROTATION_ID, d.data_right_rotation_id);
            view.set(
                DisplayC::DATA_BILLBOARD_RENDER_CONSTRAINTS_ID,
                d.data_billboard_render_constraints_id,
            );
            view.set(
                DisplayC::DATA_BRIGHTNESS_OVERRIDE_ID,
                d.data_brightness_override_id,
            );
            view.set(DisplayC::DATA_VIEW_RANGE_ID, d.data_view_range_id);
            view.set(DisplayC::DATA_SHADOW_RADIUS_ID, d.data_shadow_radius_id);
            view.set(DisplayC::DATA_SHADOW_STRENGTH_ID, d.data_shadow_strength_id);
            view.set(DisplayC::DATA_WIDTH_ID, d.data_width_id);
            view.set(DisplayC::DATA_HEIGHT_ID, d.data_height_id);
            view.set(
                DisplayC::DATA_GLOW_COLOR_OVERRIDE_ID,
                d.data_glow_color_override_id,
            );
        }
        if let Some(t) = &loaded.text
            && let Some(mut view) = synced.view::<TextDisplayC>()
        {
            view.set(TextDisplayC::DATA_TEXT_ID, t.data_text_id.clone());
            view.set(TextDisplayC::DATA_LINE_WIDTH_ID, t.data_line_width_id);
            view.set(
                TextDisplayC::DATA_BACKGROUND_COLOR_ID,
                t.data_background_color_id,
            );
            view.set(TextDisplayC::DATA_TEXT_OPACITY_ID, t.data_text_opacity_id);
            view.set(TextDisplayC::DATA_STYLE_FLAGS_ID, t.data_style_flags_id);
        }
    }
}

/// `Display.addAdditionalSaveData` from the synced slots: the settings as the codecs read them, defaults included.
pub(in crate::game) fn write_display_nbt(body: &DisplayBody, tag: &mut Tag) {
    let Tag::Compound(fields) = tag else { return };
    let real = |v: f32| Tag::Float(if v == 0.0 { 0 } else { v.to_bits() });
    let floats = |parts: &[f32]| Tag::List(parts.iter().copied().map(real).collect());
    let d = body.display();
    let transform = Tag::compound([
        ("translation", floats(&d.data_translation_id)),
        ("left_rotation", floats(&d.data_left_rotation_id)),
        ("scale", floats(&d.data_scale_id)),
        ("right_rotation", floats(&d.data_right_rotation_id)),
    ]);
    let billboard = Billboard::ALL
        .get(d.data_billboard_render_constraints_id as usize)
        .copied()
        .unwrap_or(Billboard::Fixed);
    for (key, value) in [
        ("transformation", transform),
        ("billboard", Tag::String(billboard.name().into())),
        (
            "interpolation_duration",
            Tag::Int(d.data_transformation_interpolation_duration_id),
        ),
        (
            "teleport_duration",
            Tag::Int(d.data_pos_rot_interpolation_duration_id),
        ),
        ("view_range", real(d.data_view_range_id)),
        ("shadow_radius", real(d.data_shadow_radius_id)),
        ("shadow_strength", real(d.data_shadow_strength_id)),
        ("width", real(d.data_width_id)),
        ("height", real(d.data_height_id)),
        (
            "glow_color_override",
            Tag::Int(d.data_glow_color_override_id),
        ),
    ] {
        fields.insert(key.into(), value);
    }
    fields.remove(&"start_interpolation".into());
    let light = d.data_brightness_override_id;
    if light == -1 {
        fields.remove(&"brightness".into());
    } else {
        fields.insert(
            "brightness".into(),
            Tag::compound([
                ("block", Tag::Int((light >> 4) & 0xF)),
                ("sky", Tag::Int((light >> 20) & 0xF)),
            ]),
        );
    }
    let Some(t) = body.text() else { return };
    let flags = t.data_style_flags_id;
    let alignment = if flags & ALIGN_LEFT != 0 {
        TextAlignment::Left
    } else if flags & ALIGN_RIGHT != 0 {
        TextAlignment::Right
    } else {
        TextAlignment::Center
    };
    let bit = |mask: i8| Tag::Byte(i8::from(flags & mask != 0));
    for (key, value) in [
        ("text", t.data_text_id.0.clone()),
        ("line_width", Tag::Int(t.data_line_width_id)),
        ("background", Tag::Int(t.data_background_color_id)),
        ("text_opacity", Tag::Byte(t.data_text_opacity_id)),
        ("shadow", bit(SHADOW)),
        ("see_through", bit(SEE_THROUGH)),
        ("default_background", bit(DEFAULT_BACKGROUND)),
        ("alignment", Tag::String(alignment.name().into())),
    ] {
        fields.insert(key.into(), value);
    }
}

/// Keep only the fields the display's synced slots do not own.
pub(in crate::game) fn strip_display_nbt(display: &DisplayNbt, tag: &mut Tag) {
    let Tag::Compound(fields) = tag else { return };
    let text: &[&str] = if display.text.is_some() {
        &TEXT_KEYS
    } else {
        &[]
    };
    for &key in DISPLAY_KEYS.iter().chain(text) {
        fields.remove(&key.into());
    }
}
