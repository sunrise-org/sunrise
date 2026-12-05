//! ComponentSerialization.CODEC and Style.Serializer.MAP_CODEC decoding of
//! SNBT text components, with the data-fixer-upper error messages
//! (ComponentArgument, StyleArgument and component-valued item data).
use super::codec::{get, no_key, not_list, not_map};
use sunrise_core::nbt::{Compound, Tag};

/// A DataResult error: its message and whether it carries a partial result.
struct E {
    msg: String,
    partial: bool,
}
type R = Result<(), E>;
fn err(msg: impl Into<String>) -> R {
    Err(E {
        msg: msg.into(),
        partial: false,
    })
}
fn partial(msg: impl Into<String>) -> R {
    Err(E {
        msg: msg.into(),
        partial: true,
    })
}
/// Codec.either.
fn either(first: R, second: impl FnOnce() -> R) -> R {
    let a = match first {
        Ok(()) => return Ok(()),
        Err(e) => e,
    };
    let b = match second() {
        Ok(()) => return Ok(()),
        Err(e) => e,
    };
    if a.partial {
        return Err(a);
    }
    if b.partial {
        return Err(b);
    }
    err(format!(
        "Failed to parse either. First: {}; Second: {}",
        a.msg, b.msg
    ))
}
fn is_string(t: &Tag) -> bool {
    matches!(t, Tag::String(_))
}
fn string(t: &Tag) -> R {
    if is_string(t) {
        Ok(())
    } else {
        err("Not a string")
    }
}
fn string_of(t: &Tag) -> Option<String> {
    match t {
        Tag::String(s) => Some(s.to_string_lossy()),
        _ => None,
    }
}
/// ListCodec: element errors (newest first) with the decoded rest as partial.
fn list(t: &Tag, element: &dyn Fn(&Tag) -> R) -> Result<usize, E> {
    let Tag::List(items) = t else {
        return Err(E {
            msg: not_list(t),
            partial: false,
        });
    };
    let mut errors: Vec<String> = Vec::new();
    let mut ok = 0;
    for i in items {
        match element(i) {
            Ok(()) => ok += 1,
            Err(e) => {
                if e.partial {
                    ok += 1;
                }
                errors.push(e.msg);
            }
        }
    }
    if errors.is_empty() {
        return Ok(ok);
    }
    errors.reverse();
    Err(E {
        msg: errors.join("; "),
        partial: true,
    })
}
/// ExtraCodecs.nonEmptyList(listOf(element)).
fn non_empty_list(t: &Tag, element: &dyn Fn(&Tag) -> R) -> R {
    match list(t, element) {
        Ok(0) => err("List must have contents"),
        Ok(_) => Ok(()),
        Err(e) if !e.partial => Err(e),
        Err(e) => {
            // The partial result is validated too.
            let decoded = match t {
                Tag::List(items) => items.iter().filter(|i| element(i).is_ok()).count(),
                _ => 0,
            };
            if decoded == 0 {
                err(format!("{}; List must have contents", e.msg))
            } else {
                Err(e)
            }
        }
    }
}
fn bool_value(t: &Tag) -> R {
    if super::codec::is_number(t) {
        Ok(())
    } else {
        err("Not a number")
    }
}
/// Identifier.CODEC.
pub fn identifier(t: &Tag) -> Result<(), String> {
    let Some(s) = string_of(t) else {
        return Err("Not a string".into());
    };
    let (ns, path) = match s.split_once(':') {
        Some(("", p)) => ("minecraft".to_owned(), p.to_owned()),
        Some((n, p)) => (n.to_owned(), p.to_owned()),
        None => ("minecraft".to_owned(), s.clone()),
    };
    let ns_ok = ns != ".."
        && ns
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '.' | '-'));
    if !ns_ok {
        return Err(format!(
            "Not a valid resource location: {s} Non [a-z0-9_.-] character in namespace of location: {ns}:{path}"
        ));
    }
    let path_ok = path.chars().all(|c| {
        c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '.' | '-' | '/')
    });
    if !path_ok {
        return Err(format!(
            "Not a valid resource location: {s} Non [a-z0-9/._-] character in path of location: {ns}:{path}"
        ));
    }
    Ok(())
}
/// TextColor.CODEC.
fn color(t: &Tag) -> R {
    let Some(s) = string_of(t) else {
        return partial("Not a string");
    };
    if let Some(hex) = s.strip_prefix('#') {
        let digits = hex.strip_prefix(['+', '-']).unwrap_or(hex);
        let valid = !digits.is_empty() && digits.chars().all(|c| c.is_ascii_hexdigit());
        return match i64::from_str_radix(hex, 16) {
            Ok(v) if valid && i32::try_from(v).is_ok() => {
                if (0..=0xFF_FFFF).contains(&v) {
                    Ok(())
                } else {
                    partial(format!("Color value out of range: {s}"))
                }
            }
            _ => partial(format!("Invalid color value: {s}")),
        };
    }
    if sunrise_game_data::text::named_color(&s).is_some() {
        Ok(())
    } else {
        partial(format!("Invalid color name: {s}"))
    }
}
/// ExtraCodecs.ARGB_COLOR_CODEC: an int, or a list of four floats.
fn argb_color(t: &Tag) -> R {
    either(bool_value(t), || {
        let floats = list(t, &|e| {
            if super::codec::is_number(e) {
                Ok(())
            } else {
                err("Not a number")
            }
        })?;
        match floats {
            4 => Ok(()),
            n if n > 4 => partial("Input is not a list of 4 elements"),
            _ => err("Input is not a list of 4 elements"),
        }
    })
}
/// An action's payload codec over the event compound (`t` is the whole event, for error text).
type Payload = fn(&Compound, &Tag) -> R;
/// A required field of an event payload.
fn required<'t>(map: &'t Compound, t: &Tag, key: &str) -> Result<&'t Tag, E> {
    get(map, key).ok_or_else(|| E {
        msg: no_key(key, t),
        partial: true,
    })
}
fn within(result: Result<(), String>) -> R {
    result.or_else(partial)
}
/// ExtraCodecs.CHAT_STRING.
fn chat_string(t: &Tag) -> R {
    let Some(s) = string_of(t) else {
        return partial("Not a string");
    };
    match s
        .chars()
        .find(|&c| !sunrise_game_data::text::is_allowed_chat_character(c))
    {
        Some(c) => partial(format!("Disallowed chat character: '{c}'")),
        None => Ok(()),
    }
}
/// Codec.INT validated to `min..=max` (`message` is vanilla's range error).
fn int_in(t: &Tag, min: i32, max: i32, message: impl FnOnce(i32) -> String) -> R {
    let Some(n) = sunrise_core::nbt::numeric_int(t) else {
        return partial("Not a number");
    };
    if (min..=max).contains(&n) {
        Ok(())
    } else {
        partial(message(n))
    }
}
/// ExtraCodecs.UNTRUSTED_URI: a `java.net.URI` whose scheme is http or https.
fn untrusted_uri(t: &Tag) -> R {
    let Some(s) = string_of(t) else {
        return partial("Not a string");
    };
    let uri = sunrise_core::java_uri::parse(&s).map_err(|e| E {
        msg: e.to_string(),
        partial: true,
    })?;
    match uri.scheme().map(str::to_ascii_lowercase).as_deref() {
        None => partial(format!("Missing protocol in URI: {s}")),
        Some("http" | "https") => Ok(()),
        Some(_) => partial(format!("Unsupported protocol in URI: {s}")),
    }
}
/// Item.CODEC: an identifier other than `minecraft:air`.
fn item_id(t: &Tag) -> R {
    within(identifier(t))?;
    match string_of(t).as_deref() {
        Some("air" | "minecraft:air" | ":air") => partial("Item must not be minecraft:air"),
        _ => Ok(()),
    }
}
/// UUIDUtil.LENIENT_CODEC: four ints (as an int array or a list), or `UUID.fromString` text.
fn uuid(t: &Tag) -> R {
    let four = |n: usize| {
        if n == 4 {
            Ok(())
        } else {
            partial("Input is not a list of 4 ints")
        }
    };
    match t {
        Tag::IntArray(ints) => four(ints.len()),
        Tag::List(items) if items.iter().all(super::codec::is_number) => four(items.len()),
        Tag::String(s) => {
            let s = s.to_string_lossy();
            match sunrise_core::text::parse_java_uuid(&s) {
                Some(_) => Ok(()),
                None => partial(format!("Invalid UUID {s}")),
            }
        }
        _ => partial("Not a string"),
    }
}
fn open_url(map: &Compound, t: &Tag) -> R {
    untrusted_uri(required(map, t, "url")?)
}
fn open_file(map: &Compound, t: &Tag) -> R {
    string(required(map, t, "path")?).or_else(|e| partial(e.msg))
}
fn command(map: &Compound, t: &Tag) -> R {
    chat_string(required(map, t, "command")?)
}
fn show_dialog(map: &Compound, t: &Tag) -> R {
    match required(map, t, "dialog")? {
        Tag::Compound(_) => Ok(()),
        d => within(identifier(d)),
    }
}
fn change_page(map: &Compound, t: &Tag) -> R {
    int_in(required(map, t, "page")?, 1, i32::MAX, |n| {
        format!("Value must be positive: {n}")
    })
}
fn copy_to_clipboard(map: &Compound, t: &Tag) -> R {
    string(required(map, t, "value")?).or_else(|e| partial(e.msg))
}
fn custom(map: &Compound, t: &Tag) -> R {
    within(identifier(required(map, t, "id")?))
}
fn show_text(map: &Compound, t: &Tag) -> R {
    component(required(map, t, "value")?).or_else(|e| partial(e.msg))
}
fn show_item(map: &Compound, t: &Tag) -> R {
    item_id(required(map, t, "id")?)?;
    if let Some(count) = get(map, "count") {
        int_in(count, 1, 99, |n| {
            format!("Value must be within range [1;99]: {n}")
        })?;
    }
    if let Some(components) = get(map, "components")
        && !matches!(components, Tag::Compound(_))
    {
        return partial(not_map(components));
    }
    within(sunrise_world::item_defaults::validate_stack_tag(t))
}
fn show_entity(map: &Compound, t: &Tag) -> R {
    within(identifier(required(map, t, "id")?))?;
    uuid(required(map, t, "uuid")?)?;
    match get(map, "name") {
        Some(name) => component(name).or_else(|e| partial(e.msg)),
        None => Ok(()),
    }
}
/// A KeyDispatch over an action enum (`Unknown element name:`) that decodes the action's own payload.
fn action_event(t: &Tag, actions: &[(&str, Payload)]) -> R {
    let Tag::Compound(map) = t else {
        return partial(not_map(t));
    };
    let Some(action) = get(map, "action") else {
        return partial(no_key("action", t));
    };
    let Some(name) = string_of(action) else {
        return partial("Not a string");
    };
    let Some((_, payload)) = actions.iter().find(|(a, _)| *a == name) else {
        return partial(format!("Unknown element name:{name}"));
    };
    payload(map, t)
}
const CLICK_ACTIONS: &[(&str, Payload)] = &[
    ("open_url", open_url),
    ("open_file", open_file),
    ("run_command", command),
    ("suggest_command", command),
    ("show_dialog", show_dialog),
    ("change_page", change_page),
    ("copy_to_clipboard", copy_to_clipboard),
    ("custom", custom),
];
const HOVER_ACTIONS: &[(&str, Payload)] = &[
    ("show_text", show_text),
    ("show_item", show_item),
    ("show_entity", show_entity),
];
/// The `click_event` and `hover_event` fields of a style: the one validator for SNBT, JSON and pack text.
fn style_events(map: &Compound) -> R {
    if let Some(v) = get(map, "click_event") {
        let action = match v {
            Tag::Compound(m) => get(m, "action").and_then(string_of),
            _ => None,
        };
        if action.as_deref() == Some("open_file") {
            return partial("Click event type not allowed: OPEN_FILE");
        }
        action_event(v, CLICK_ACTIONS)?;
    }
    if let Some(v) = get(map, "hover_event") {
        action_event(v, HOVER_ACTIONS)?;
    }
    Ok(())
}
/// A style compound's events through [`style_events`], so a pack description refuses what a command does.
pub fn validate_style_events(events: &Compound) -> Result<(), String> {
    style_events(events).map_err(|e| e.msg)
}
/// Style.Serializer.MAP_CODEC (every field optional; errors keep a partial style).
fn style_fields(map: &Compound) -> R {
    if let Some(c) = get(map, "color") {
        color(c)?;
    }
    if let Some(c) = get(map, "shadow_color")
        && let Err(e) = argb_color(c)
    {
        return partial(e.msg);
    }
    for key in [
        "bold",
        "italic",
        "underlined",
        "strikethrough",
        "obfuscated",
    ] {
        if let Some(v) = get(map, key)
            && bool_value(v).is_err()
        {
            return partial("Not a number");
        }
    }
    style_events(map)?;
    if let Some(v) = get(map, "insertion")
        && !is_string(v)
    {
        return partial("Not a string");
    }
    if let Some(v) = get(map, "font")
        && let Err(m) = identifier(v)
    {
        return partial(m);
    }
    Ok(())
}
fn selector_string(t: &Tag) -> bool {
    let Some(s) = string_of(t) else { return false };
    let reg = super::args::Registries {
        permission: 4,
        ..Default::default()
    };
    let mut r = super::Reader::new(&s);
    super::selector::parse(&mut r, &reg, true).is_ok() && !r.can_read()
}
fn optional_component(map: &Compound, key: &str) -> bool {
    get(map, key).is_none_or(|v| component(v).is_ok())
}
/// The content codecs (PlainText, Translatable, Keybind, Score, Selector, Nbt, Object).
fn content(kind: &str, map: &Compound) -> bool {
    match kind {
        "text" => get(map, "text").is_some_and(is_string),
        "translatable" => {
            get(map, "translate").is_some_and(is_string)
                && get(map, "fallback").is_none_or(is_string)
                && get(map, "with").is_none_or(|w| matches!(w, Tag::List(_)))
        }
        "keybind" => get(map, "keybind").is_some_and(is_string),
        "score" => match get(map, "score") {
            Some(Tag::Compound(s)) => {
                get(s, "name").is_some_and(is_string) && get(s, "objective").is_some_and(is_string)
            }
            _ => false,
        },
        "selector" => {
            get(map, "selector").is_some_and(selector_string)
                && optional_component(map, "separator")
        }
        "nbt" => {
            let path_ok = get(map, "nbt")
                .and_then(string_of)
                .is_some_and(|p| sunrise_game_data::nbt_path::NbtPath::parse(&p).is_ok());
            let source = if let Some(e) = get(map, "entity") {
                selector_string(e)
            } else if let Some(b) = get(map, "block") {
                string_of(b).is_some_and(|s| {
                    let reg = super::args::Registries::default();
                    let mut r = super::Reader::new(&s);
                    super::ArgType::BlockPos.parse(&mut r, &reg).is_ok() && !r.can_read()
                })
            } else if let Some(s) = get(map, "storage") {
                identifier(s).is_ok()
            } else {
                false
            };
            path_ok && source && optional_component(map, "separator")
        }
        "object" => {
            let kind = get(map, "object").and_then(string_of);
            let atlas = || {
                get(map, "sprite").is_some_and(|s| identifier(s).is_ok())
                    && get(map, "atlas").is_none_or(|a| identifier(a).is_ok())
            };
            let player = || get(map, "player").is_some();
            match kind.as_deref() {
                Some("atlas") => atlas(),
                Some("player") => player(),
                Some(_) => false,
                None => atlas() || player(),
            }
        }
        _ => false,
    }
}
const CONTENT_TYPES: [&str; 7] = [
    "text",
    "translatable",
    "keybind",
    "score",
    "selector",
    "nbt",
    "object",
];
fn full(t: &Tag) -> R {
    let Tag::Compound(map) = t else {
        return err(not_map(t));
    };
    let contents_ok = if let Some(ty) = get(map, "type") {
        let Some(name) = string_of(ty) else {
            return err("Not a string");
        };
        if !CONTENT_TYPES.contains(&name.as_str()) {
            return err(format!("Unknown element id: {name}"));
        }
        content(&name, map)
    } else {
        CONTENT_TYPES.iter().any(|k| content(k, map))
    };
    if !contents_ok {
        return err("No matching codec found");
    }
    if let Some(extra) = get(map, "extra") {
        match non_empty_list(extra, &component) {
            Ok(()) => {}
            Err(e) => return partial(e.msg),
        }
    }
    style_fields(map)
}
fn component(t: &Tag) -> R {
    either(either(string(t), || non_empty_list(t, &component)), || {
        full(t)
    })
}
/// ComponentSerialization.CODEC.parse: the error message on failure.
pub fn decode(t: &Tag) -> Result<(), String> {
    sunrise_world::item_defaults::validate_text_tag(t)?;
    component(t).map_err(|e| e.msg)
}
/// Style.Serializer.CODEC.parse.
pub fn decode_style(t: &Tag) -> Result<(), String> {
    sunrise_world::item_defaults::validate_style_tag(t)?;
    match t {
        Tag::Compound(map) => style_fields(map).map_err(|e| e.msg),
        _ => Err(not_map(t)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn style(snbt: &str) -> Result<(), String> {
        decode_style(&sunrise_core::nbt::parse_snbt(snbt).unwrap().0)
    }

    #[test]
    fn shadow_color_and_server_click_actions_are_checked() {
        assert_eq!(style("{shadow_color:-1}"), Ok(()));
        assert_eq!(style("{shadow_color:[1.0f,0.5f,0.0f,1.0f]}"), Ok(()));
        assert!(style("{shadow_color:\"red\"}").is_err());
        assert!(style("{shadow_color:[1.0f,0.5f]}").is_err());
        assert_eq!(
            style("{click_event:{action:open_file,path:\"x\"}}"),
            Err("Click event type not allowed: OPEN_FILE".to_owned())
        );
        assert_eq!(
            style("{click_event:{action:copy_to_clipboard,value:\"x\"}}"),
            Ok(())
        );
    }

    #[test]
    fn event_payloads_are_decoded_by_their_action() {
        let accepted = [
            "{click_event:{action:change_page,page:2}}",
            "{click_event:{action:open_url,url:\"https://example.com/a\"}}",
            "{click_event:{action:run_command,command:\"/say hi\"}}",
            "{click_event:{action:custom,id:\"a:b\"}}",
            "{hover_event:{action:show_text,value:\"tip\"}}",
            "{hover_event:{action:show_item,id:\"minecraft:stone\",count:3}}",
            "{hover_event:{action:show_entity,id:\"minecraft:pig\",uuid:[I;1,2,3,4],name:\"n\"}}",
            "{hover_event:{action:show_entity,id:\"pig\",uuid:\"00000000-0000-0001-0000-000000000002\"}}",
        ];
        for snbt in accepted {
            assert_eq!(style(snbt), Ok(()), "{snbt}");
        }
        let refused = [
            "{click_event:{action:change_page,page:0}}",
            "{click_event:{action:change_page,page:-3}}",
            "{click_event:{action:change_page,page:\"1\"}}",
            "{click_event:{action:open_url,url:\"ftp://example.com\"}}",
            "{click_event:{action:open_url,url:\"example.com\"}}",
            "{click_event:{action:open_url,url:5}}",
            "{click_event:{action:run_command,command:\"§k\"}}",
            "{click_event:{action:suggest_command,command:7}}",
            "{click_event:{action:copy_to_clipboard,value:7}}",
            "{click_event:{action:custom,id:\"Bad Id\"}}",
            "{hover_event:{action:show_text,value:{type:\"bogus\"}}}",
            "{hover_event:{action:show_item,id:\"minecraft:air\"}}",
            "{hover_event:{action:show_item,id:\"minecraft:stone\",count:0}}",
            "{hover_event:{action:show_item,id:\"minecraft:stone\",components:1}}",
            "{hover_event:{action:show_entity,id:\"minecraft:pig\",uuid:[I;1,2,3]}}",
            "{hover_event:{action:show_entity,id:\"minecraft:pig\",uuid:\"nope\"}}",
            "{hover_event:{action:show_entity,id:\"minecraft:pig\",uuid:[I;1,2,3,4],name:{type:\"bogus\"}}}",
        ];
        for snbt in refused {
            assert!(style(snbt).is_err(), "{snbt}");
        }
    }
}
