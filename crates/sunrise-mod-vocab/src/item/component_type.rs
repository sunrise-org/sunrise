//! Custom data component type registration (`Hooks::component_types`) and the typed
//! key a mod reads and writes its component through.

use crate::{ComponentId, Host, ItemResource, StackError, Tag};
use std::fmt;
use std::hash::{Hash, Hasher};

/// Whether a custom component's value is sent to clients.
///
/// The sync audience is fixed at registration: changing it between mod versions changes what
/// clients see. Neither audience changes persistence or equality, since both persist the value
/// in the stack component patch and take part in stack equality; per-stack instance identity is
/// the separate opt-out from merging equality.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, sunrise_mod_api_macros::Wire)]
#[non_exhaustive]
pub enum ComponentSync {
    /// The value persists in the stack component patch and syncs to clients that negotiated
    /// custom component types.
    #[default]
    Clients,
    /// The value persists in the stack component patch and takes part in stack equality.
    /// The registration freeze keeps it in the known-component registry so persistence,
    /// parse, declared defaults, ingredients and loot lookups accept the id, but gives it
    /// no wire id, so it is never sent to a client. Client-bound text redacts it from
    /// hover and display patches. A client-side registration of the same id reads only
    /// values it set locally.
    ServerOnly,
}

/// A custom NBT data component type registered by a mod in [`crate::Hooks::component_types`].
///
/// Use [`ComponentType::new`] (or `id.into()`) for an ordinary component type, and
/// [`ComponentKey::registration`] for a typed registration that ties the id to a codec and a
/// [`ComponentSync`] audience. The `sync` field picks whether the value syncs to clients that
/// negotiated custom component types (`Clients`, the default) or stays known for persistence,
/// parse, defaults, ingredients and loot without crossing the wire (`ServerOnly`).
///
/// Use [`ComponentType::per_stack_instance_identity`] when the component carries a per-stack
/// instance identifier that must not prevent stacking or duplicate across split/clone copies.
/// [`ComponentType::shared_value`] is for a value that copies of a stack share and a mod changes
/// in place. [`ComponentType::encoding_key`] names what its Java value compares, and
/// [`ComponentType::cached_encoding`] is for one that Java saves through its encoder cache.
#[derive(Clone, Debug, PartialEq, Eq, sunrise_mod_api_macros::Wire)]
#[non_exhaustive]
pub struct ComponentType {
    /// Explicit `namespace:path` component ID (such as `"mymod:charge"`).
    pub id: String,
    /// Sync audience for this component type.
    pub sync: ComponentSync,
    /// Opt-in per-stack instance identity semantics:
    /// - **Stacking:** ignored by stack-merging equality (`ItemStack.isSameItemSameComponents`),
    ///   so a stack carrying this component merges with an otherwise identical stack with or
    ///   without one; damage and ordinary component differences still prevent merging.
    /// - **Copying:** preserved on whole-stack moves, ordinary copies, saves and network round
    ///   trips, and stripped only from the newly created stack on a partial split
    ///   (`ItemStack.split`) or creative middle-click clone (`Slot.safeClone`).
    /// - **Sync:** still compared by container slot listeners, remote slots, equipment change
    ///   sync and hashed-stack verification so an ID assigned without a count change reaches
    ///   the client.
    pub per_stack_instance_identity: bool,
    /// Opt-in shared mutable values, as a Java component value is one object that copies of a
    /// stack refer to:
    /// - **Identity:** setting the component, or reading it from a save or a packet, makes a new
    ///   value; every copy of that stack shares it, including the server's record of what each
    ///   client was last sent. Read it with [`ItemStack::shared`](crate::ItemStack::shared).
    /// - **In-place change:** [`SharedComponent::mutate`](crate::SharedComponent::mutate) changes
    ///   it for all of them at once, and by itself sends no slot update.
    /// - **Equality:** stacks still compare by value, so a newly set value is sent where it
    ///   differs from the last one sent.
    pub shared_value: bool,
    /// What the Java value's `equals` and `hashCode` read, the whole value unless named. The
    /// encoder cache finds a value by it, on its own with [`Self::cached_encoding`] and always
    /// inside a stack that a built-in component holds, as Java caches `minecraft:container`,
    /// `minecraft:bundle_contents` and the like. Stacking and slot updates compare the whole
    /// value whatever it names.
    pub encoding_key: EncodingKey,
    /// Opt-in `DataComponentType.Builder.cacheEncoding()`:
    /// - **Saving:** saved stacks (inventories, containers, item entities, `/data get`) write the
    ///   form first saved for an equal [`Self::encoding_key`], even after the value has changed.
    ///   Only a changed key, or the entry's loss, saves the value as it is.
    /// - **Clicks:** a client's guess at a clicked slot is compared with the hash of the form first
    ///   hashed for an equal key, so a value changed in place under the same key is no wrong guess
    ///   and is not sent.
    /// - **Lifetime:** the cache holds the 512 entries used last, shared with the built-in
    ///   components that Java caches. It survives `/reload`, starts empty with each world and is
    ///   never saved.
    /// - **Scope:** reads, packets, stacking and other slot updates use the value, and so does
    ///   [`ItemStack::to_nbt`](crate::ItemStack::to_nbt).
    pub cached_encoding: bool,
}

/// What a component's Java value compares ([`ComponentType::encoding_key`]): the fields that its
/// `equals` and `hashCode` read. They read the same ones, both of the value as it is now, unless
/// [`EncodingKey::hashed_by`] or [`EncodingKey::hashed_at_creation`] says otherwise.
#[derive(Clone, Debug, Default, PartialEq, Eq, sunrise_mod_api_macros::Wire)]
#[non_exhaustive]
pub struct EncodingKey {
    equals: Option<Vec<String>>,
    hash: Option<Vec<String>>,
    at_creation: bool,
}

impl EncodingKey {
    /// The whole value, as a Java record compares. Also the `Default`.
    pub fn whole_value() -> Self {
        Self::default()
    }

    /// These fields of a compound value, by their saved names; one that is absent equals only
    /// another absent one. Values that differ only in other fields share one saved form. A value
    /// that is no compound is compared whole.
    pub fn fields<S: Into<String>>(fields: impl IntoIterator<Item = S>) -> Self {
        Self {
            equals: Some(fields.into_iter().map(Into::into).collect()),
            ..Self::default()
        }
    }

    /// This key for a value whose `hashCode` reads only `fields`, as `ItemStack`'s leaves out the
    /// count that its `matches` compares. The cache finds an entry by the hash its value had when
    /// it was saved, then compares the value as it is now, so a field changed in place that only
    /// `equals` reads still finds the form saved before the change. Such an entry also answers
    /// another value that equals the changed one.
    pub fn hashed_by<S: Into<String>>(mut self, fields: impl IntoIterator<Item = S>) -> Self {
        self.hash = Some(fields.into_iter().map(Into::into).collect());
        self
    }

    /// This key for a class that computes its hash once, in its constructor, while `equals` reads
    /// the value as it is now. A [`shared_value`](ComponentType::shared_value) then keeps its first
    /// hash through every [`SharedComponent::mutate`](crate::SharedComponent::mutate), so once
    /// saved it finds that form whatever changes in it. A value set anew, or read from a save or a
    /// packet, is a new object with a hash of its own. Without `shared_value` nothing changes in
    /// place, and this has no effect.
    pub fn hashed_at_creation(mut self) -> Self {
        self.at_creation = true;
        self
    }

    /// The fields that `equals` compares, None for the whole value.
    pub fn equals_fields(&self) -> Option<&[String]> {
        self.equals.as_deref()
    }

    /// The fields that `hashCode` reads, None for the whole value.
    pub fn hash_fields(&self) -> Option<&[String]> {
        self.hash.as_deref().or(self.equals_fields())
    }

    /// Whether `hashCode` is the one the value had when it was made.
    pub fn is_hashed_at_creation(&self) -> bool {
        self.at_creation
    }
}

impl ComponentType {
    /// Create an ordinary custom component type registration for `id`.
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            sync: ComponentSync::Clients,
            per_stack_instance_identity: false,
            shared_value: false,
            encoding_key: EncodingKey::default(),
            cached_encoding: false,
        }
    }

    /// Set the sync audience for this component type.
    pub fn sync(mut self, sync: ComponentSync) -> Self {
        self.sync = sync;
        self
    }

    /// Keep this component's value on the server: persist, parse and compare it, but never
    /// send it to a client.
    pub fn server_only(self) -> Self {
        self.sync(ComponentSync::ServerOnly)
    }

    /// Mark this component type as a per-stack instance identity.
    pub fn per_stack_instance_identity(mut self) -> Self {
        self.per_stack_instance_identity = true;
        self
    }

    /// Share this component type's values between copies of a stack.
    pub fn shared_value(mut self) -> Self {
        self.shared_value = true;
        self
    }

    /// Name what this component type's Java value compares.
    pub fn encoding_key(mut self, key: EncodingKey) -> Self {
        self.encoding_key = key;
        self
    }

    /// Save this component type's values through the encoder cache.
    pub fn cached_encoding(mut self) -> Self {
        self.cached_encoding = true;
        self
    }
}

impl From<String> for ComponentType {
    fn from(id: String) -> Self {
        Self::new(id)
    }
}

impl From<&str> for ComponentType {
    fn from(id: &str) -> Self {
        Self::new(id)
    }
}

/// NBT codec for a typed custom component value ([`ComponentKey`]).
///
/// The shape fits [`crate::Component`]: `encode` and `decode` take and return NBT tags, so a
/// [`ComponentKey`] works anywhere a component descriptor does. `encode` must be deterministic
/// and total for values the mod sets: equal values encode to equal tags, type for type, because
/// stack equality and merging compare the encoded tag. `decode` returns `None` for a tag of
/// another shape (a hand-edited save or a value written by an older version); callers treat
/// that as absent-but-present (see [`ComponentKey::get`]).
// no wire: holds function pointers for component NBT (de)serialization; never crosses the wire.
// exhaustive: mods construct codecs as a struct literal of its encode and decode function pointers.
pub struct ComponentCodec<T> {
    /// Encode a live value into its NBT tag. Must be deterministic and total for values the mod
    /// sets: equal values encode to equal tags, type for type.
    pub encode: fn(&T) -> Tag,
    /// Decode an NBT tag back into a live value, or `None` for a tag of another shape.
    pub decode: fn(&Tag) -> Option<T>,
}

impl<T> ComponentCodec<T> {
    /// A codec from its encode and decode function pointers.
    pub const fn new(encode: fn(&T) -> Tag, decode: fn(&Tag) -> Option<T>) -> Self {
        Self { encode, decode }
    }
}

impl<T> Clone for ComponentCodec<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for ComponentCodec<T> {}

impl<T> fmt::Debug for ComponentCodec<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ComponentCodec")
            .field("type", &std::any::type_name::<T>())
            .finish()
    }
}

/// Reason a [`ComponentKey`] could not be created.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ComponentKeyError {
    /// The supplied component id is not a valid namespaced `namespace:path` id.
    InvalidId {
        /// The refused id, exactly as supplied.
        id: String,
    },
}

impl fmt::Display for ComponentKeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidId { id } => write!(
                f,
                "invalid component id {id:?}: a namespaced `namespace:path` id is required"
            ),
        }
    }
}

impl std::error::Error for ComponentKeyError {}

/// A typed handle to one custom component type.
///
/// A key identifies a component by its namespaced id and carries the codec and registration
/// policy a mod uses to read, write, and register it. Cache the key with the mod and keep it
/// across reconnect: registration is startup-scoped, not session-scoped. Equality and hashing
/// use the id only: two keys for one id are the same component type, while codec and sync are
/// registration policy, not identity. A key implements [`crate::Component`], so it works
/// anywhere a component descriptor does, including stack editor get, set and remove.
// no wire: holds function pointers for component NBT (de)serialization; never crosses the wire.
// exhaustive: fields are private and constructed only through ComponentKey::new and its builders.
pub struct ComponentKey<T> {
    id: ComponentId,
    codec: ComponentCodec<T>,
    sync: ComponentSync,
    per_stack_instance_identity: bool,
}

impl<T> ComponentKey<T> {
    /// A key for the namespaced component id `id` with `codec`.
    ///
    /// Refuses ids that are not a namespaced `namespace:path` identifier, naming the refused id
    /// in [`ComponentKeyError::InvalidId`]. The default sync audience is
    /// [`ComponentSync::Clients`] and per-stack instance identity is off.
    pub fn new(id: &str, codec: ComponentCodec<T>) -> Result<Self, ComponentKeyError> {
        let id = ComponentId::new(id)
            .ok_or_else(|| ComponentKeyError::InvalidId { id: id.to_owned() })?;
        Ok(Self {
            id,
            codec,
            sync: ComponentSync::Clients,
            per_stack_instance_identity: false,
        })
    }

    /// Set the sync audience for this component.
    pub fn sync(mut self, sync: ComponentSync) -> Self {
        self.sync = sync;
        self
    }

    /// Keep this component's value on the server: persist, parse and compare it, but never
    /// send it to a client.
    pub fn server_only(self) -> Self {
        self.sync(ComponentSync::ServerOnly)
    }

    /// Mark this component as a per-stack instance identity.
    pub fn per_stack_instance_identity(mut self) -> Self {
        self.per_stack_instance_identity = true;
        self
    }

    /// The namespaced component id.
    pub fn id(&self) -> &ComponentId {
        &self.id
    }

    /// The sync audience this key registers with.
    pub fn sync_audience(&self) -> ComponentSync {
        self.sync
    }

    /// The codec this key encodes and decodes values with.
    pub fn codec(&self) -> ComponentCodec<T> {
        self.codec
    }

    /// The registration this key contributes to [`crate::Hooks::component_types`].
    ///
    /// Register it in [`crate::Hooks::component_types`] before content loads. Invalid,
    /// duplicate, and built-in-colliding ids are refused at the registration freeze before the
    /// component registry completes. The key itself is cached by the mod and survives
    /// reconnect: registration is startup-scoped, not session-scoped.
    pub fn registration(&self) -> ComponentType {
        let mut registration = ComponentType::new(self.id.as_str()).sync(self.sync);
        registration.per_stack_instance_identity = self.per_stack_instance_identity;
        registration
    }

    /// The effective value of this component on `resource`: its own patch value else the item
    /// default, decoded with the key's codec.
    ///
    /// Returns `None` when the component is absent, removed, or the stored tag does not decode
    /// (a malformed or foreign-shape tag from a hand-edited save or an older version is treated
    /// as absent-but-present).
    pub fn get(&self, host: &dyn Host, resource: &ItemResource) -> Option<T> {
        let value = resource.value(host, &self.id)?;
        (self.codec.decode)(&value)
    }

    /// A copy of `resource` with this component set to the encoding of `value`.
    pub fn with(
        &self,
        host: &dyn Host,
        resource: &ItemResource,
        value: &T,
    ) -> Result<ItemResource, StackError> {
        let tag = (self.codec.encode)(value);
        resource.with_component(host, &self.id, tag)
    }

    /// A copy of `resource` with this component removed.
    pub fn without(&self, host: &dyn Host, resource: &ItemResource) -> ItemResource {
        resource.without_component(host, &self.id)
    }
}

impl<T> Clone for ComponentKey<T> {
    fn clone(&self) -> Self {
        Self {
            id: self.id.clone(),
            codec: self.codec,
            sync: self.sync,
            per_stack_instance_identity: self.per_stack_instance_identity,
        }
    }
}

impl<T> fmt::Debug for ComponentKey<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ComponentKey")
            .field("id", &self.id)
            .field("codec", &self.codec)
            .field("sync", &self.sync)
            .field(
                "per_stack_instance_identity",
                &self.per_stack_instance_identity,
            )
            .finish()
    }
}

impl<T> PartialEq for ComponentKey<T> {
    fn eq(&self, other: &Self) -> bool {
        self.id.as_str() == other.id.as_str()
    }
}

impl<T> Eq for ComponentKey<T> {}

impl<T> Hash for ComponentKey<T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.id.as_str().hash(state);
    }
}

/// A [`ComponentKey`] works anywhere a [`crate::Component`] descriptor does, such as stack
/// editor get, set and remove.
impl<T> crate::Component for ComponentKey<T> {
    type Value = T;

    fn id(&self) -> &str {
        self.id.as_str()
    }

    fn decode(&self, value: &Tag) -> Option<T> {
        (self.codec.decode)(value)
    }

    fn encode(&self, value: T) -> Tag {
        (self.codec.encode)(&value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::hash_map::DefaultHasher;

    #[derive(Debug, PartialEq)]
    struct Charge(u32);

    fn charge_codec() -> ComponentCodec<Charge> {
        ComponentCodec::new(
            |value| Tag::Int(value.0 as i32),
            |tag| match tag {
                Tag::Int(value) if *value >= 0 => Some(Charge(*value as u32)),
                _ => None,
            },
        )
    }

    #[test]
    fn invalid_ids_are_refused_by_name() {
        for id in ["bare", "My Mod:charge", ""] {
            let result = ComponentKey::new(id, charge_codec());
            assert_eq!(
                result.unwrap_err(),
                ComponentKeyError::InvalidId { id: id.to_owned() }
            );
        }
    }

    #[test]
    fn codec_roundtrips_through_a_key() {
        let key = ComponentKey::new("mymod:charge", charge_codec()).unwrap();
        let codec = key.codec();
        let tag = (codec.encode)(&Charge(42));
        assert_eq!(tag, Tag::Int(42));
        assert_eq!((codec.decode)(&tag), Some(Charge(42)));
        assert_eq!((codec.decode)(&Tag::String("42".into())), None);
    }

    #[test]
    fn registration_carries_id_sync_and_identity() {
        let key = ComponentKey::new("mymod:charge", charge_codec()).unwrap();
        let registration = key.registration();
        assert_eq!(registration.id, "mymod:charge");
        assert_eq!(registration.sync, ComponentSync::Clients);
        assert!(!registration.per_stack_instance_identity);

        let server = ComponentKey::new("mymod:charge", charge_codec())
            .unwrap()
            .server_only()
            .per_stack_instance_identity();
        let registration = server.registration();
        assert_eq!(registration.id, "mymod:charge");
        assert_eq!(registration.sync, ComponentSync::ServerOnly);
        assert!(registration.per_stack_instance_identity);
    }

    #[test]
    fn key_equality_and_hash_use_id_only() {
        let clients = ComponentKey::new("mymod:charge", charge_codec()).unwrap();
        let server = clients.clone().server_only().per_stack_instance_identity();
        assert_eq!(clients, server);

        let hash = |key: &ComponentKey<Charge>| {
            let mut hasher = DefaultHasher::new();
            key.hash(&mut hasher);
            hasher.finish()
        };
        assert_eq!(hash(&clients), hash(&server));
    }

    #[test]
    fn key_reads_writes_and_removes_a_component_on_item_resource() {
        use crate::prelude::ItemsHost;
        use crate::testing::FakeHost;

        let mut host = FakeHost::new();
        let id = crate::Identifier::parse("mymod:wand").unwrap();
        host.registries.resolve_items([id.clone()]).unwrap();
        let resource =
            ItemResource::of(&crate::ItemStack::new(host.item_key(&id).unwrap(), 1).unwrap());
        let key = ComponentKey::new("mymod:charge", charge_codec()).unwrap();

        assert_eq!(key.get(&host, &resource), None);

        let charged = key.with(&host, &resource, &Charge(7)).unwrap();
        assert_eq!(key.get(&host, &charged), Some(Charge(7)));
        assert_eq!(key.get(&host, &resource), None);

        let removed = key.without(&host, &charged);
        assert_eq!(key.get(&host, &removed), None);

        let malformed = resource
            .with_component(&host, key.id(), Tag::String("x".into()))
            .unwrap();
        assert_eq!(key.get(&host, &malformed), None);
    }
}
