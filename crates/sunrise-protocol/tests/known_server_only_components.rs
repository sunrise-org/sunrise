//! Known-component registry vs wire IDs, and client-bound patch redaction.
use sunrise_core::nbt::Tag;
use sunrise_core::vanilla_bytes::Writer;
use sunrise_protocol::buf::{Codec, OptionalCompoundTag, Reader, TrustedComponent};
use sunrise_protocol::item::custom::{self, InstallError};

#[test]
fn known_registry_includes_server_only_while_wire_ids_exclude_them() {
    assert_eq!(
        custom::install(
            200,
            vec!["example:shown".into()],
            vec!["example:shown".into()]
        ),
        Err(InstallError::DuplicateName)
    );
    custom::install(
        200,
        vec!["example:shown".into()],
        vec!["example:secret".into(), "example:hidden".into()],
    )
    .unwrap();

    assert!(custom::known("example:shown"));
    assert!(custom::known("example:secret"));
    assert_eq!(custom::id("example:shown"), Some(200));
    assert_eq!(custom::id("example:secret"), None);
    assert!(!custom::is_server_only("example:shown"));
    assert!(custom::is_server_only("example:secret"));
    assert!(custom::is_server_only("example:hidden"));
    assert_eq!(
        custom::entries().collect::<Vec<_>>(),
        vec![(200, "example:shown")]
    );
    let known: Vec<_> = custom::known_entries().collect();
    assert!(known.contains(&"example:shown"));
    assert!(known.contains(&"example:secret"));
    assert!(known.contains(&"example:hidden"));
    assert_eq!(
        custom::server_only_entries().collect::<Vec<_>>(),
        vec!["example:hidden", "example:secret"]
    );

    let mut patch = Tag::compound([
        ("minecraft:damage", Tag::Int(3)),
        ("example:shown", Tag::Int(1)),
        ("example:secret", Tag::Int(9)),
        ("!example:hidden", Tag::compound([] as [(&str, Tag); 0])),
        (
            "minecraft:bundle_contents",
            Tag::List(vec![Tag::compound([
                ("id", Tag::String("minecraft:stone".into())),
                (
                    "components",
                    Tag::compound([
                        ("example:secret", Tag::Int(4)),
                        ("minecraft:custom_name", Tag::String("kept".into())),
                    ]),
                ),
            ])]),
        ),
    ]);
    custom::redact_server_only_patch(&mut patch);
    let Tag::Compound(entries) = &patch else {
        panic!("patch stays a compound");
    };
    assert!(entries.get_str("minecraft:damage").is_some());
    assert!(entries.get_str("example:shown").is_some());
    assert!(entries.get_str("example:secret").is_none());
    assert!(entries.get_str("!example:hidden").is_none());
    let nested = entries
        .get_str("minecraft:bundle_contents")
        .and_then(|tag| match tag {
            Tag::List(items) => items.first(),
            _ => None,
        })
        .and_then(|item| item.get("components"))
        .expect("nested stack keeps a components patch");
    assert!(nested.get("example:secret").is_none());
    assert!(nested.get("minecraft:custom_name").is_some());

    let mut only_secret = Tag::compound([("example:secret", Tag::Int(1))]);
    custom::redact_server_only_patch(&mut only_secret);
    assert!(matches!(&only_secret, Tag::Compound(entries) if entries.is_empty()));

    let mut hover = Tag::compound([(
        "hover_event",
        Tag::compound([
            ("action", Tag::String("show_item".into())),
            ("id", Tag::String("minecraft:stone".into())),
            (
                "components",
                Tag::compound([
                    ("example:shown", Tag::Int(1)),
                    ("example:secret", Tag::Int(2)),
                ]),
            ),
        ]),
    )]);
    custom::redact_server_only_text(&mut hover);
    let components = hover
        .get("hover_event")
        .and_then(|event| event.get("components"))
        .expect("clients component stays on the hover");
    assert!(components.get("example:shown").is_some());
    assert!(components.get("example:secret").is_none());

    let mut already_empty = Tag::compound([
        ("components", Tag::compound([] as [(&str, Tag); 0])),
        (
            "custom_data",
            Tag::compound([("components", Tag::compound([] as [(&str, Tag); 0]))]),
        ),
    ]);
    custom::redact_server_only_text(&mut already_empty);
    let Tag::Compound(entries) = &already_empty else {
        panic!("text stays a compound");
    };
    let outer = entries
        .get_str("components")
        .expect("empty components stays");
    assert!(matches!(outer, Tag::Compound(inner) if inner.is_empty()));
    let nested = entries
        .get_str("custom_data")
        .and_then(|data| data.get("components"))
        .expect("nested empty components stays");
    assert!(matches!(nested, Tag::Compound(inner) if inner.is_empty()));

    let mut only_secret_components = Tag::compound([
        (
            "components",
            Tag::compound([("example:secret", Tag::Int(1))]),
        ),
        ("text", Tag::String("kept".into())),
    ]);
    custom::redact_server_only_text(&mut only_secret_components);
    let Tag::Compound(entries) = &only_secret_components else {
        panic!("text stays a compound");
    };
    assert!(entries.get_str("components").is_none());
    assert!(entries.get_str("text").is_some());

    let hover = Tag::compound([
        ("text", Tag::String("".into())),
        (
            "hover_event",
            Tag::compound([
                ("action", Tag::String("show_item".into())),
                ("id", Tag::String("minecraft:stone".into())),
                (
                    "components",
                    Tag::compound([
                        ("example:shown", Tag::Int(1)),
                        ("example:secret", Tag::Int(2)),
                    ]),
                ),
            ]),
        ),
    ]);
    let mut w = Writer::new();
    TrustedComponent::write(&hover, &mut w);
    let mut r = Reader::new(&w.data);
    let read_back = r.nbt().expect("hover text round-trips");
    let components = read_back
        .get("hover_event")
        .and_then(|event| event.get("components"))
        .expect("components stays on the wire hover");
    assert!(components.get("example:secret").is_none());
    assert!(components.get("example:shown").is_some());

    let block_entity = Tag::compound([
        ("id", Tag::String("minecraft:chest".into())),
        (
            "components",
            Tag::compound([
                ("example:shown", Tag::Int(1)),
                ("example:secret", Tag::Int(2)),
            ]),
        ),
    ]);
    let mut w = Writer::new();
    OptionalCompoundTag::write(&block_entity, &mut w);
    let mut r = Reader::new(&w.data);
    let read_back = OptionalCompoundTag::read(&mut r).expect("block entity round-trips");
    let components = read_back.get("components").expect("components stays");
    assert!(components.get("example:secret").is_none());
    assert!(components.get("example:shown").is_some());
}
