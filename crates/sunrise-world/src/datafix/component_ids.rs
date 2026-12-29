//! Item component fixes that also follow a component's id into `tooltip_display.hidden_components`
//! and the removed components (`!id`) of a patch.
use super::Cx;
use super::dynamic::{as_str, is_list, namespaced, remove, set, stream, string, update};
use super::schema::Ty;
use sunrise_core::nbt::{Compound, JavaString, Tag};

/// `ExtraDataFixUtils.fixComponentsIds`: `ids` gives what a namespaced id becomes. With
/// `rename_values` the present components move to their new ids too.
fn fix_component_ids(
    components: &mut Tag,
    ids: &dyn Fn(String) -> Vec<String>,
    rename_values: bool,
) {
    update(components, "minecraft:tooltip_display", |mut tooltip| {
        update(&mut tooltip, "hidden_components", |hidden| {
            if !is_list(Some(&hidden)) {
                return hidden;
            }
            let fixed =
                stream(Some(&hidden))
                    .into_iter()
                    .flat_map(|entry| match as_str(Some(&entry)) {
                        Some(id) => ids(namespaced(&id)).iter().map(|id| string(id)).collect(),
                        None => vec![entry],
                    });
            Tag::List(fixed.collect())
        });
        tooltip
    });
    let Tag::Compound(map) = components else {
        return;
    };
    let mut fixed = Compound::new();
    for (key, value) in std::mem::take(map) {
        let name = key.to_string_lossy();
        if let Some(removed) = name.strip_prefix('!') {
            for id in ids(namespaced(removed)) {
                fixed.insert(JavaString::from(format!("!{id}").as_str()), value.clone());
            }
        } else if rename_values {
            for id in ids(namespaced(&name)) {
                fixed.insert(JavaString::from(id.as_str()), value.clone());
            }
        } else {
            fixed.insert(key, value);
        }
    }
    *map = fixed;
}

/// `DataComponentRemainderFix`: one component of every component map.
pub(super) fn component_fix(cx: &mut Cx, id: &str, new_id: &str, f: impl Fn(Tag) -> Option<Tag>) {
    cx.each(Ty::DataComponents, |c| {
        let renamed = |name: String| vec![if name == id { new_id.to_owned() } else { name }];
        fix_component_ids(c, &renamed, false);
        if let Some(component) = remove(c, id)
            && let Some(new) = f(component)
        {
            set(c, new_id, new);
        }
    });
}

/// `RemoveDataComponentFix`.
pub(super) fn remove_component(cx: &mut Cx, id: &str) {
    split_component(cx, id, &[]);
}

/// `SwingAnimationComponentSplitFix`: the component `id` becomes each of `new_ids`.
pub(super) fn split_component(cx: &mut Cx, id: &str, new_ids: &[&str]) {
    cx.each(Ty::DataComponents, |c| {
        let split = |name: String| {
            if name == id {
                new_ids.iter().map(|new| (*new).to_owned()).collect()
            } else {
                vec![name]
            }
        };
        fix_component_ids(c, &split, true);
    });
}
