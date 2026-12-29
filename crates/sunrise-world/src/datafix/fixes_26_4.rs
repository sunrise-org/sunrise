//! Fixes of 26.4 (keys 5116 to 5125).
use super::dynamic::{
    as_bool, as_str, as_string, boolean, namespaced, remove, rename, rename_and_fix, set, string,
};
use super::schema::{Key, Ty, key};
use super::{BLENDING_VERSION, Cx, FixFn, read_hooks, renamer, reread_as};
use sunrise_core::nbt::Tag;

pub(super) fn register(out: &mut Vec<(Key, FixFn)>) {
    out.push((key(5116, 0), move_noise_biomes));
    out.push((key(BLENDING_VERSION as u32, 0), |cx| {
        cx.each_out(Ty::Chunk, blending_data)
    }));
    // The chunk is read again with the schema that types its fluid names.
    out.push((key(5123, 0), |cx| {
        let k = cx.k;
        cx.each(Ty::Chunk, |c| {
            reread_as(Ty::Chunk, k, c)?;
            read_hooks(Ty::Chunk, c, k)
        });
    }));
    out.push((key(5123, 0), |cx| {
        let flowing = renamer(&[
            ("minecraft:flowing_water", "minecraft:water"),
            ("minecraft:flowing_lava", "minecraft:lava"),
        ]);
        cx.each_out(Ty::FluidName, |name| {
            if let Some(new) = as_str(Some(name)).and_then(|fluid| flowing(&fluid)) {
                *name = string(new);
            }
        });
    }));
    out.push((key(5125, 0), default_component_sounds));
}

// ------------------------------------------------------------------ 5116

const STATUSES_WITHOUT_BIOMES: [&str; 4] = [
    "minecraft:empty",
    "minecraft:structure_starts",
    "minecraft:structure_references",
    "minecraft:noise_biomes",
];
const ALL_STATUSES: [&str; 11] = [
    "minecraft:empty",
    "minecraft:structure_starts",
    "minecraft:structure_references",
    "minecraft:noise_biomes",
    "minecraft:biomes",
    "minecraft:terrain",
    "minecraft:features",
    "minecraft:initialize_light",
    "minecraft:light",
    "minecraft:spawn",
    "minecraft:full",
];

/// `MoveNoiseBiomesFix`: the 4x4x4 biomes become `noise_biomes`, and a chunk that had them goes
/// back to that status to run the `biomes` step again.
fn move_noise_biomes(cx: &mut Cx) {
    cx.each(Ty::Chunk, |c| {
        move_biomes(c);
        update_status_and_retrogen(c);
    });
}

fn move_biomes(c: &mut Tag) {
    let Some(Tag::List(sections)) = c.get_mut("sections") else {
        return;
    };
    // The sections read as typed values only if all of them do.
    if !sections.iter().all(|s| matches!(s, Tag::Compound(_))) {
        return;
    }
    for section in sections {
        if let Some(biomes @ Tag::Compound(_)) = remove(section, "biomes") {
            set(section, "noise_biomes", biomes);
        }
    }
}

fn update_status_and_retrogen(c: &mut Tag) {
    rename_and_fix(c, "Status", "status", |status| {
        let biomes = namespaced(&as_string(Some(&status), "")) == "minecraft:biomes";
        Some(if biomes {
            string("minecraft:noise_biomes")
        } else {
            status
        })
    });
    rename(c, "below_zero_retrogen", "retrogen");
    let status = namespaced(&as_string(c.get("status"), "minecraft:empty"));
    let needs_biomes = !STATUSES_WITHOUT_BIOMES.contains(&status.as_str());
    let previous = c.get("retrogen").cloned();
    if needs_biomes {
        set(c, "status", string("minecraft:noise_biomes"));
    }
    if let Some(mut retrogen) = previous {
        let target = namespaced(&as_string(retrogen.get("target_status"), "minecraft:empty"));
        let rerun = statuses_to_rerun(&status, &target, needs_biomes);
        set(&mut retrogen, "statuses_to_rerun", Tag::List(rerun));
        set(&mut retrogen, "has_below_zero_retrogen", boolean(true));
        set(c, "retrogen", retrogen);
    } else if needs_biomes {
        let retrogen = Tag::compound([
            (
                "statuses_to_rerun",
                Tag::List(vec![string("minecraft:biomes")]),
            ),
            ("target_status", string(&status)),
        ]);
        set(c, "retrogen", retrogen);
    }
}

/// The steps after `status` up to `target`, with `biomes` when its data has to be made.
fn statuses_to_rerun(status: &str, target: &str, always_biomes: bool) -> Vec<Tag> {
    let mut rerun = Vec::new();
    let mut collect = false;
    for step in ALL_STATUSES {
        if collect || always_biomes && step == "minecraft:biomes" {
            rerun.push(string(step));
        }
        if step == target {
            break;
        }
        collect |= step == status;
    }
    rerun
}

// ------------------------------------------------------------------ 5122

/// `BlendingDataFix`.
fn blending_data(c: &mut Tag) {
    remove(c, "blending_data");
    let overworld = c
        .get("__context")
        .and_then(|context| as_str(context.get("dimension")))
        .is_some_and(|dimension| dimension == "minecraft:overworld");
    let Some(status) = c.get("status").filter(|_| overworld) else {
        return;
    };
    let blends = |status: Option<&Tag>| {
        let status = namespaced(&as_string(status, "empty"));
        status != "minecraft:biomes" && !STATUSES_WITHOUT_BIOMES.contains(&status.as_str())
    };
    let (min_y, height) = if blends(Some(status)) {
        (-64, 384)
    } else {
        match c.get("retrogen") {
            Some(r) if blends(r.get("target_status")) => {
                if as_bool(r.get("has_below_zero_retrogen"), false) {
                    (0, 256)
                } else {
                    (-64, 384)
                }
            }
            _ => return,
        }
    };
    let data = Tag::compound([
        ("min_section", Tag::Int(min_y >> 4)),
        ("max_section", Tag::Int((min_y + height) >> 4)),
    ]);
    set(c, "blending_data", data);
}

// ------------------------------------------------------------------ 5125

/// `DefaultComponentSoundRemainderFix`: the sounds 26.3 implied are written out.
fn default_component_sounds(cx: &mut Cx) {
    cx.each(Ty::DataComponents, |c| {
        for (component, field, sound) in [
            (
                "minecraft:equippable",
                "equip_sound",
                "minecraft:item.armor.equip_generic",
            ),
            (
                "minecraft:equippable",
                "shearing_sound",
                "minecraft:item.shears.snip",
            ),
            (
                "minecraft:consumable",
                "sound",
                "minecraft:entity.generic.eat",
            ),
        ] {
            if let Some(component) = c.get_mut(component)
                && component.get(field).is_none()
            {
                set(component, field, string(sound));
            }
        }
    });
}
