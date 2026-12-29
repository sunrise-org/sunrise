//! Connection query properties, server address parsing, and handshake intent
//! host encoding/decoding (Vanilla 26.4 `QueryProperties`,
//! `ServerConnectionDetails`, and `ServerAddress`).
use crate::{
    Error, Result,
    packets::{
        configuration::{Transfer, TransferProperty},
        handshake::MAX_HOST_LENGTH,
    },
};
use std::collections::{HashMap, hash_map::Entry};
use sunrise_core::java_hash_map::JavaHashMap;

/// Key used to preserve the original DNS target (`host:port`) when SRV
/// redirection or resolution rewrites the connected host/port.
pub const KEY_ORIGIN_ADDRESS: &str = "_o";
/// Key used for the `id@host` shorthand and `allowed-connection-ids` gate.
pub const KEY_ID: &str = "_id";

/// Percent-encoded connection query properties (`net.minecraft.network.QueryProperties`).
///
/// Preserves entry order; duplicate keys keep the last value, matching
/// Guava's `ImmutableMap.Builder.buildKeepingLast()`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct QueryProperties {
    entries: Vec<(String, String)>,
}

impl QueryProperties {
    pub fn empty() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn entries(&self) -> &[(String, String)] {
        &self.entries
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.entries
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    /// Build from an iterator of `(key, value)` pairs, keeping the last value
    /// for duplicate keys (`ImmutableMap.Builder.buildKeepingLast`).
    pub fn from_pairs<I, K, V>(pairs: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<String>,
    {
        let mut entries: Vec<(String, String)> = Vec::new();
        let mut index: HashMap<String, usize> = HashMap::new(); // LOOKUP
        for (k, v) in pairs {
            let v = v.into();
            match index.entry(k.into()) {
                Entry::Occupied(at) => entries[*at.get()].1 = v,
                Entry::Vacant(at) => {
                    entries.push((at.key().clone(), v));
                    at.insert(entries.len() - 1);
                }
            }
        }
        Self { entries }
    }

    /// Build from `ClientboundTransferPacket` wire properties, which vanilla reads into a
    /// `HashMap` (`ByteBufCodecs.map(HashMap::new, ..)`) whose order the next handshake keeps.
    /// Without `_o`, which `remoteConnection` strips; refused, before any property is copied, when
    /// the handshake's `host?query` is over its limit for a host of `host_units` characters.
    pub fn from_transfer_properties(
        properties: &[TransferProperty],
        host_units: usize,
    ) -> std::result::Result<Self, TransferRefusal> {
        // `new HashMap(min(count, 65536))` rounds that capacity up to a power of two.
        let capacity = properties.len().min(65536).next_power_of_two();
        // ORDER: java.util.HashMap
        let mut map: JavaHashMap<&str, &str> = JavaHashMap::with_expected_entries(capacity * 3 / 4);
        for property in properties {
            map.put(property.key.as_str(), property.value.as_str());
        }
        let length = (map.entries())
            .filter(|(key, _)| **key != KEY_ORIGIN_ADDRESS)
            .fold(host_units, |sum, (key, value)| {
                let value = if value.is_empty() {
                    0
                } else {
                    1 + url_encoded_len(value)
                };
                // One more for the `?` or `&` before it.
                sum + 1 + url_encoded_len(key) + value
            });
        if length > MAX_HOST_LENGTH {
            return Err(TransferRefusal::TooLong {
                excess: length - MAX_HOST_LENGTH,
            });
        }
        Ok(Self {
            entries: (map.into_iter())
                .filter(|(key, _)| *key != KEY_ORIGIN_ADDRESS)
                .map(|(key, value)| (key.to_owned(), value.to_owned()))
                .collect(),
        })
    }

    /// Convert to `ClientboundTransferPacket` wire properties.
    pub fn to_transfer_properties(&self) -> Vec<TransferProperty> {
        self.entries
            .iter()
            .map(|(key, value)| TransferProperty {
                key: key.clone(),
                value: value.clone(),
            })
            .collect()
    }

    /// Parse `QueryProperties.fromString` (splitting on `&`, `key=value` or
    /// `key` with empty value, URL-decoding with UTF-8).
    pub fn from_string(flat: &str) -> Result<Self> {
        if flat.is_empty() {
            return Ok(Self::empty());
        }
        let mut pairs = Vec::new();
        for property in flat.split('&') {
            let (key, value) = match property.find('=') {
                Some(sep) => (
                    url_decode(&property[..sep])?,
                    url_decode(&property[sep + 1..])?,
                ),
                None => (url_decode(property)?, String::new()),
            };
            pairs.push((key, value));
        }
        Ok(Self::from_pairs(pairs))
    }

    /// Return a copy with `key` set to `value` (`QueryProperties.with`).
    pub fn with(&self, key: impl Into<String>, value: impl Into<String>) -> Self {
        let mut entries = self.entries.clone();
        let key = key.into();
        let value = value.into();
        if let Some(existing) = entries.iter_mut().find(|(k, _)| *k == key) {
            existing.1 = value;
        } else {
            entries.push((key, value));
        }
        Self { entries }
    }

    /// Return a copy without `key`.
    pub fn without(&self, key: &str) -> Self {
        Self {
            entries: self
                .entries
                .iter()
                .filter(|(k, _)| k != key)
                .cloned()
                .collect(),
        }
    }

    /// Serialize to a query string (`QueryProperties.asString`).
    /// Empty values omit the `=` separator.
    pub fn as_string(&self) -> String {
        let mut out = String::new();
        for (idx, (key, value)) in self.entries.iter().enumerate() {
            if idx > 0 {
                out.push('&');
            }
            out.push_str(&url_encode(key));
            if !value.is_empty() {
                out.push('=');
                out.push_str(&url_encode(value));
            }
        }
        out
    }
}

/// Why a transfer's target cannot be connected to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransferRefusal {
    /// `HostAndPort.fromParts` refuses the host or the port.
    InvalidAddress,
    /// `ClientIntentionPacket` cannot carry the host and its properties: characters over the limit.
    TooLong { excess: usize },
}

impl std::fmt::Display for TransferRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidAddress => f.write_str("Invalid transfer address"),
            Self::TooLong { excess } => write!(
                f,
                "String too big (was {} characters, max {MAX_HOST_LENGTH})",
                MAX_HOST_LENGTH + excess
            ),
        }
    }
}

/// Parsed server address with optional query properties (`ServerAddress`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerAddress {
    pub host: String,
    pub port: u16,
    pub properties: QueryProperties,
}

impl ServerAddress {
    pub fn new(host: impl Into<String>, port: u16, properties: QueryProperties) -> Self {
        Self {
            host: host.into(),
            port,
            properties,
        }
    }

    /// `handleTransfer`'s `new ServerAddress(host, port, QueryProperties.fromMap(properties))`.
    pub fn from_transfer(transfer: &Transfer) -> std::result::Result<Self, TransferRefusal> {
        let port = u16::try_from(transfer.port).map_err(|_| TransferRefusal::InvalidAddress)?;
        let host = match transfer.host.strip_prefix('[') {
            Some(rest) => (rest.strip_suffix(']')).filter(|host| host.contains(':')),
            // One colon is a port, which `fromParts` takes separately; more are an IPv6 address.
            None => Some(transfer.host.as_str()).filter(|host| host.matches(':').count() != 1),
        }
        .filter(|host| !host.is_empty())
        .ok_or(TransferRefusal::InvalidAddress)?;
        let units = host.encode_utf16().count();
        let properties = QueryProperties::from_transfer_properties(&transfer.properties, units)?;
        Ok(Self::new(host, port, properties))
    }

    /// A typed address with its connection properties:
    /// 1. Splits query properties after the last `?`.
    /// 2. Extracts `id@host` shorthand before the first `@` into `_id`.
    /// 3. Parses `host`, `host:port`, or `[v6]:port` (default port 25565).
    pub fn parse(input: &str) -> Option<Self> {
        let mut rest = input;
        let mut properties = QueryProperties::empty();
        if let Some(query_start) = rest.rfind('?') {
            properties = QueryProperties::from_string(&rest[query_start + 1..]).ok()?;
            rest = &rest[..query_start];
        }
        if let Some(user_end) = rest.find('@') {
            properties = properties.with(KEY_ID, &rest[..user_end]);
            rest = &rest[user_end + 1..];
        }
        let (host, port) = crate::servers::parse_address(rest)?;
        if host.is_empty() {
            return None;
        }
        Some(Self {
            host,
            port,
            properties,
        })
    }

    /// `ServerAddress.withHostAndPort`: replace host and port while keeping properties.
    pub fn with_host_and_port(&self, host: impl Into<String>, port: u16) -> Self {
        Self {
            host: host.into(),
            port,
            properties: self.properties.clone(),
        }
    }

    /// Build `ServerConnectionDetails` for a resolved host/port, preserving
    /// `_o` when SRV or resolution changed the target.
    pub fn connection_details(
        &self,
        resolved_host: &str,
        resolved_port: u16,
    ) -> ServerConnectionDetails {
        ServerConnectionDetails::remote_connection(
            &self.host,
            self.port,
            resolved_host,
            resolved_port,
            &self.properties,
        )
    }

    /// Format as `host:port` or `host:port?props` (`ServerAddress.toString`).
    pub fn format_address(&self) -> String {
        let base = if self.host.contains(':') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        };
        if self.properties.is_empty() {
            base
        } else {
            format!("{base}?{}", self.properties.as_string())
        }
    }
}

/// Connection details carried in `ClientIntentionPacket` (`ServerConnectionDetails`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerConnectionDetails {
    pub host: String,
    pub port: u16,
    pub properties: QueryProperties,
}

impl ServerConnectionDetails {
    pub fn plain(host: impl Into<String>, port: u16) -> Self {
        Self {
            host: host.into(),
            port,
            properties: QueryProperties::empty(),
        }
    }

    /// `ServerConnectionDetails.remoteConnection`:
    /// Strips any client-supplied `_o` and sets `_o=<original_host>:<original_port>`
    /// whenever the resolved host or port differs from the original.
    pub fn remote_connection(
        original_host: &str,
        original_port: u16,
        resolved_host: &str,
        resolved_port: u16,
        extra_properties: &QueryProperties,
    ) -> Self {
        let same = original_host == resolved_host && original_port == resolved_port;
        let has_origin = extra_properties.get(KEY_ORIGIN_ADDRESS).is_some();
        if same && !has_origin {
            return Self {
                host: original_host.to_owned(),
                port: original_port,
                properties: extra_properties.clone(),
            };
        }
        let mut properties = if has_origin {
            extra_properties.without(KEY_ORIGIN_ADDRESS)
        } else {
            extra_properties.clone()
        };
        if !same {
            properties = properties.with(
                KEY_ORIGIN_ADDRESS,
                format!("{original_host}:{original_port}"),
            );
        }
        Self {
            host: resolved_host.to_owned(),
            port: resolved_port,
            properties,
        }
    }

    /// `ServerConnectionDetails.hostForIntentPacket`: `host` or `host?props`.
    pub fn host_for_intent_packet(&self) -> String {
        if self.properties.is_empty() {
            self.host.clone()
        } else {
            format!("{}?{}", self.host, self.properties.as_string())
        }
    }

    /// `ServerConnectionDetails.fromIntentPacket`: split at first `?` and parse properties.
    pub fn from_intent_packet(host: &str, port: u16) -> Result<Self> {
        let (actual_host, properties) = match host.find('?') {
            Some(query_start) => (
                &host[..query_start],
                QueryProperties::from_string(&host[query_start + 1..])?,
            ),
            None => (host, QueryProperties::empty()),
        };
        Ok(Self {
            host: actual_host.to_owned(),
            port,
            properties,
        })
    }

    /// Convenience accessor for `_id` (`details.properties().get("_id")`).
    pub fn connection_id(&self) -> Option<&str> {
        self.properties.get(KEY_ID)
    }

    /// Convenience accessor for `_o` (`details.properties().get("_o")`).
    pub fn origin_address(&self) -> Option<&str> {
        self.properties.get(KEY_ORIGIN_ADDRESS)
    }
}

/// A byte [`url_encode`] writes as one character: those `URLEncoder` keeps, and the space.
fn is_one_character(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'*' | b' ')
}

/// The length of [`url_encode`]'s text, without building it.
fn url_encoded_len(input: &str) -> usize {
    (input.bytes())
        .map(|b| if is_one_character(b) { 1 } else { 3 })
        .sum()
}

/// Java's form encoding of the UTF-8 bytes.
fn url_encode(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        match b {
            b' ' => out.push('+'),
            _ if is_one_character(b) => out.push(b as char),
            _ => {
                out.push('%');
                out.push(HEX[(b >> 4) as usize] as char);
                out.push(HEX[(b & 0x0F) as usize] as char);
            }
        }
    }
    out
}

/// Java's form decoding into UTF-8.
fn url_decode(input: &str) -> Result<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' => {
                if i + 2 >= bytes.len() {
                    return Err(Error::new(format!(
                        "URLDecoder: Incomplete trailing escape (%) pattern in {input:?}"
                    )));
                }
                let hi = hex_val(bytes[i + 1]).ok_or_else(|| {
                    Error::new(format!("URLDecoder: Illegal hex characters in {input:?}"))
                })?;
                let lo = hex_val(bytes[i + 2]).ok_or_else(|| {
                    Error::new(format!("URLDecoder: Illegal hex characters in {input:?}"))
                })?;
                out.push((hi << 4) | lo);
                i += 3;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    Ok(crate::buf::java_utf8(&out))
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_properties_percent_encoding_and_empty_values() {
        let props =
            QueryProperties::from_string("flag&a=hello+world&b=%2Fpath%3D1&empty=").unwrap();
        assert_eq!(props.get("flag"), Some(""));
        assert_eq!(props.get("a"), Some("hello world"));
        assert_eq!(props.get("b"), Some("/path=1"));
        assert_eq!(props.get("empty"), Some(""));
        // Empty values omit '=' on re-serialization (`QueryProperties.asString`).
        assert_eq!(props.as_string(), "flag&a=hello+world&b=%2Fpath%3D1&empty");
        // Round-trip preserves map equality.
        let reparsed = QueryProperties::from_string(&props.as_string()).unwrap();
        assert_eq!(reparsed, props);
    }

    #[test]
    fn query_properties_keeps_last_on_duplicate_keys_and_rejects_bad_percent() {
        let props = QueryProperties::from_string("k=first&k=second").unwrap();
        assert_eq!(props.get("k"), Some("second"));
        assert_eq!(props.entries().len(), 1);
        assert!(QueryProperties::from_string("k=%2").is_err());
        assert!(QueryProperties::from_string("k=%ZZ").is_err());
        // Java decodes the bytes with replacement characters, it does not refuse them.
        let malformed = QueryProperties::from_string("k=%FF").unwrap();
        assert_eq!(malformed.get("k"), Some("\u{fffd}"));
    }

    #[test]
    fn server_address_parses_id_shorthand_and_query_properties() {
        let addr = ServerAddress::parse("lobby-1@play.example.org:25566?mode=mini&bare").unwrap();
        assert_eq!(addr.host, "play.example.org");
        assert_eq!(addr.port, 25566);
        assert_eq!(addr.properties.get("_id"), Some("lobby-1"));
        assert_eq!(addr.properties.get("mode"), Some("mini"));
        assert_eq!(addr.properties.get("bare"), Some(""));

        // `id@host` overwrites any `_id` from query string (vanilla's order).
        let override_id = ServerAddress::parse("from_at@example.org?_id=from_query").unwrap();
        assert_eq!(override_id.properties.get("_id"), Some("from_at"));

        // Invalid percent encoding rejects the address.
        assert!(ServerAddress::parse("example.org?bad=%GG").is_none());
    }

    #[test]
    fn srv_rewrite_preserves_original_dns_target_and_strips_spoofed_origin() {
        let addr =
            ServerAddress::parse("conn1@play.example.org?_o=spoof.invalid:1&custom=v").unwrap();
        // Same host & port: strips spoofed `_o` and does not add a new `_o`.
        let direct = addr.connection_details("play.example.org", 25565);
        assert_eq!(direct.host, "play.example.org");
        assert_eq!(direct.port, 25565);
        assert_eq!(direct.origin_address(), None);
        assert_eq!(direct.connection_id(), Some("conn1"));
        assert_eq!(direct.properties.get("custom"), Some("v"));

        // SRV redirected to backend: sets `_o=play.example.org:25565`.
        let redirected = addr.connection_details("backend.example.org.", 25570);
        assert_eq!(redirected.host, "backend.example.org.");
        assert_eq!(redirected.port, 25570);
        assert_eq!(redirected.origin_address(), Some("play.example.org:25565"));
        assert_eq!(redirected.connection_id(), Some("conn1"));

        // Intent packet round-trip preserves `_o`, `_id`, and custom properties.
        let encoded_host = redirected.host_for_intent_packet();
        let decoded = ServerConnectionDetails::from_intent_packet(&encoded_host, 25570).unwrap();
        assert_eq!(decoded, redirected);
    }

    #[test]
    fn transfer_properties_round_trip_through_query_properties() {
        let wire = properties(&[("_id", "arena-2"), ("token", "a/b=c")]);
        let props = QueryProperties::from_transfer_properties(&wire, 0).unwrap();
        assert_eq!(props.to_transfer_properties(), wire);
        let details = ServerConnectionDetails::remote_connection(
            "transfer.example.org",
            25570,
            "transfer.example.org",
            25570,
            &props,
        );
        let wire_host = details.host_for_intent_packet();
        assert_eq!(
            wire_host,
            "transfer.example.org?_id=arena-2&token=a%2Fb%3Dc"
        );
        for (host, target) in [
            ("transfer.example.org", "transfer.example.org"),
            ("[::1]", "::1"),
        ] {
            let transfer = transfer(host, 25570, wire.clone());
            assert_eq!(
                ServerAddress::from_transfer(&transfer),
                Ok(ServerAddress::new(target, 25570, props.clone()))
            );
        }
    }

    fn properties(pairs: &[(&str, &str)]) -> Vec<TransferProperty> {
        (pairs.iter())
            .map(|&(key, value)| TransferProperty {
                key: key.into(),
                value: value.into(),
            })
            .collect()
    }

    fn transfer(host: &str, port: i32, properties: Vec<TransferProperty>) -> Transfer {
        Transfer {
            host: host.into(),
            port,
            properties,
        }
    }

    /// Both strings are what the 26.4 jar's `QueryProperties` and `ServerConnectionDetails` print
    /// for this packet: the `HashMap`'s order, the last value of a repeated key, `_o` at the end.
    #[test]
    fn a_transfers_properties_keep_javas_hash_map_order() {
        let wire = properties(&[
            ("token", "a/b=c"),
            ("_id", "arena-2"),
            ("mode", "x"),
            ("token", "last"),
            ("region", "eu west"),
            ("bare", ""),
            ("zeta", "1"),
        ]);
        let query = "mode=x&zeta=1&_id=arena-2&region=eu+west&bare&token=last";
        let address =
            ServerAddress::from_transfer(&transfer("play.example.org", 25565, wire)).unwrap();
        assert_eq!(address.properties.as_string(), query);
        assert_eq!(
            address
                .connection_details("backend.example.org", 25570)
                .host_for_intent_packet(),
            format!("backend.example.org?{query}&_o=play.example.org%3A25565")
        );
    }

    #[test]
    fn a_transfer_over_the_handshakes_limit_is_refused() {
        // "h.io?k=" and "%C3%A9" before the padding.
        let value = |n: usize| format!("é{}", "x".repeat(n));
        let of = |n| {
            let wire = properties(&[("k", &"y".repeat(5000)), ("k", &value(n))]);
            ServerAddress::from_transfer(&transfer("h.io", 1, wire))
        };
        let fits = of(1024 - 13).unwrap();
        let details = fits.connection_details("h.io", 1);
        assert_eq!(details.host_for_intent_packet().len(), 1024);
        assert_eq!(of(1024 - 12), Err(TransferRefusal::TooLong { excess: 1 }));
        for (host, port) in [("a:1", 1), ("", 1), ("[a]", 1), ("a", 65536), ("a", -1)] {
            assert_eq!(
                ServerAddress::from_transfer(&transfer(host, port, Vec::new())),
                Err(TransferRefusal::InvalidAddress)
            );
        }
    }

    /// `remoteConnection` strips the packet's `_o` before the handshake is written.
    #[test]
    fn a_transfers_own_origin_takes_no_room_in_the_handshake() {
        let host = "h".repeat(MAX_HOST_LENGTH);
        let of = |pairs: &[(&str, &str)]| {
            ServerAddress::from_transfer(&transfer(&host, 1, properties(pairs)))
        };
        let spoofed = "o".repeat(5000);
        let details = of(&[("_o", &spoofed)])
            .unwrap()
            .connection_details(&host, 1);
        assert_eq!(details.host_for_intent_packet(), host);
        // "?k=abc"
        assert_eq!(
            of(&[("_o", &spoofed), ("k", "abc")]),
            Err(TransferRefusal::TooLong { excess: 6 })
        );
    }

    /// An index lookup per property takes well under a second; a scan per property, minutes.
    #[test]
    fn a_packet_full_of_properties_is_indexed() {
        let wire: Vec<_> = (0..200_000)
            .map(|i| TransferProperty {
                key: format!("{i:x}"),
                value: String::new(),
            })
            .collect();
        let started = std::time::Instant::now();
        let pairs = wire.iter().map(|p| (p.key.as_str(), ""));
        assert_eq!(
            QueryProperties::from_pairs(pairs).entries().len(),
            wire.len()
        );
        assert!(matches!(
            QueryProperties::from_transfer_properties(&wire, 0),
            Err(TransferRefusal::TooLong { .. })
        ));
        assert!(started.elapsed() < std::time::Duration::from_secs(20));
    }
}
