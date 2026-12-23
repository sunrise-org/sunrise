//! Physical reply targets usable by either receiving executor without borrowing Game.
//!
//! The endpoint knows the raw-payload rules (authority, size limits, droppable
//! queues, framing preflight) but nothing about who owns the other end: a solo
//! client session and a hosted guest both implement [`Output`].
use super::{Side, Transport, connection::Epoch, encode, encoded_len, pairing::PairingPayload};
use mod_api::{
    CLIENTBOUND_PRESENTATION_PACKETS, ClientboundPlayPacket, PayloadBytes, PayloadFrameStage,
    PayloadId, PayloadSendError, SendPacketsError, Text,
};
use std::sync::{Arc, Weak};
use sunrise_protocol::{connection::Framing, frame, payload_negotiation::Phase};

/// The write side of one physical connection: where a prepared reply goes.
pub trait Output: Send + Sync {
    fn transport(&self) -> &Arc<Transport>;
    fn side(&self) -> Side;
    /// Capture the connection's current writer once: preflight and the
    /// reservation then act on that same writer. Only a connection with no
    /// writer installed refuses here; a stopped writer answers its captured
    /// limits and its reservation decides whether it still takes the body.
    fn admit(&self, phase: Phase, id: &PayloadId) -> Result<Box<dyn Admission>, PayloadSendError>;
    /// Close this physical connection for `reason`.
    fn disconnect(&self, reason: &crate::text::Text);
    /// Per-endpoint diagnostics for the payload probe, never retaining the owner.
    #[cfg(any(test, feature = "test-payload-probe"))]
    fn diagnostics(&self) -> Box<dyn Fn() -> String + Send + Sync>;
}

/// One captured write side: its frame limits and the reservation that publishes
/// the body. Capturing it once preserves the reliable preflight order.
pub trait Admission: Send {
    fn framing(&self) -> Framing;
    fn capacity(&self) -> usize;
    /// A writer that stopped accepting packets still answers its captured limits.
    /// Reliable sends leave that verdict to the reservation; droppable sends
    /// refuse it before preflight.
    fn accepts_packets(&self) -> bool;
    /// Reserve an encoded packet body; the result publishes it after the handler commits.
    fn prepare(
        self: Box<Self>,
        body: Vec<u8>,
        id: &PayloadId,
    ) -> Result<Box<dyn PreparedSend>, PayloadSendError>;
    /// Reserve a whole bundle of encoded packet bodies (opening delimiter, `bodies`, closing
    /// delimiter) as one atomic publication. Only server play outputs support bundles.
    fn prepare_bundle(
        self: Box<Self>,
        _delimiter: Vec<u8>,
        bodies: Vec<(&PayloadId, Vec<u8>)>,
    ) -> Result<Box<dyn PreparedSend>, PayloadSendError> {
        let id = bodies
            .into_iter()
            .next()
            .map(|(id, _)| id.clone())
            .unwrap_or_else(|| PayloadId("minecraft:bundle_delimiter".into()));
        Err(PayloadSendError::WrongProtocol(id))
    }
    /// Reserve a whole list of encoded packet bodies as one atomic
    /// publication, wrapped in `delimiter` on both sides when one is given.
    /// Only server play outputs support packet lists.
    fn prepare_packets(
        self: Box<Self>,
        _delimiter: Option<Vec<u8>>,
        bodies: Vec<(usize, PayloadId, Vec<u8>)>,
    ) -> Result<Box<dyn PreparedSend>, (usize, PayloadSendError)> {
        let (index, id) = bodies
            .into_iter()
            .next()
            .map(|(index, id, _)| (index, id))
            .unwrap_or_else(|| (0, PayloadId("minecraft:bundle_delimiter".into())));
        Err((index, PayloadSendError::WrongProtocol(id)))
    }
}

/// A reserved outgoing frame: publishing it is the only thing a reply can do.
pub trait PreparedSend: Send {
    fn publish(self: Box<Self>) -> Result<(), PayloadSendError>;
}

/// A hosted guest's output: it can also frame a body into an entity pairing
/// bundle. Only a play connection that belongs to a guest implements it.
pub trait HostedOutput: Output {
    fn admit_hosted(
        &self,
        phase: Phase,
        id: &PayloadId,
    ) -> Result<Box<dyn HostedAdmission>, PayloadSendError>;
}

/// A hosted admission, whose reservation can become a pairing body.
pub trait HostedAdmission: Admission {
    fn prepare_hosted(
        self: Box<Self>,
        body: Vec<u8>,
        id: &PayloadId,
    ) -> Result<Box<dyn HostedPreparedSend>, PayloadSendError>;
}

/// A hosted reservation that can hand its bytes and prepaid credit to a pairing bundle.
pub trait HostedPreparedSend: PreparedSend {
    fn into_pairing(self: Box<Self>, epoch: Arc<Epoch>) -> Arc<PairingPayload>;
}

/// The configuration task a handler finishes, named without its host type.
pub trait ConfigurationTask: Send + Sync {
    fn running_ordinal_for_type(
        &self,
        task_type: &mod_api::Identifier,
    ) -> Result<usize, mod_api::ConfigurationTaskError>;
    fn finish_ordinal_under_epoch(&self, ordinal: usize);
    fn finish_type(
        &self,
        task_type: &mod_api::Identifier,
    ) -> Result<(), mod_api::ConfigurationTaskError>;
}

#[derive(Clone)]
pub struct Endpoint {
    output: Arc<dyn Output>,
    session: Option<Weak<dyn ConfigurationTask>>,
}
/// Retains no endpoint, sender, producer, writer, transport or payload lease.
#[cfg(any(test, feature = "test-payload-probe"))]
pub(super) struct Observation {
    transport: std::sync::Weak<Transport>,
    side: Side,
    diagnostics: Box<dyn Fn() -> String + Send + Sync>,
}
#[cfg(any(test, feature = "test-payload-probe"))]
impl Observation {
    pub(super) fn same_target(&self, endpoint: &Endpoint) -> bool {
        self.transport.ptr_eq(&Arc::downgrade(endpoint.transport())) && self.side == endpoint.side()
    }
    pub(super) fn diagnostics(&self) -> String {
        let connection = match self.transport.upgrade() {
            Some(transport) => transport
                .connection
                .as_ref()
                .map(|c| c.diagnostics())
                .unwrap_or_else(|| "no connection".into()),
            None => "transport owner dropped".into(),
        };
        format!("{:?}: {connection}; {}", self.side, (self.diagnostics)())
    }
}
pub enum Prepared {
    /// A reply a physical output reserved.
    Frame(Box<dyn PreparedSend>),
    /// A `Droppable` send: it reserves nothing, and publication queues it for the writer.
    Droppable(
        Arc<super::droppable::Queue>,
        Arc<mod_api::__private::game::DropCounters>,
        Vec<u8>,
    ),
}
impl Prepared {
    pub fn publish(self) -> Result<(), PayloadSendError> {
        match self {
            Self::Frame(send) => send.publish(),
            Self::Droppable(queue, counters, body) => {
                queue.push(std::time::Instant::now(), &counters, body);
                Ok(())
            }
        }
    }
}

/// A [`mod_api::PayloadBundle`] whose entry count (at most [`mod_api::PAYLOAD_BUNDLE_LIMIT`])
/// and typed payload tokens have been validated once at the host send boundary.
///
/// [`Self::validate`] is its only constructor, so [`Endpoint::prepare_bundle`] and the host
/// send paths never repeat input validation per recipient.
pub struct ValidatedBundle<'a> {
    entries: Vec<(&'a PayloadId, &'a [u8])>,
}

impl<'a> ValidatedBundle<'a> {
    /// Validate `bundle`'s entry count, `Droppable` refusal and typed tokens via the shared validator.
    pub fn validate(bundle: &'a mod_api::PayloadBundle) -> Result<Self, PayloadSendError> {
        let entries = mod_api::__private::game::validate_payload_bundle(bundle)?;
        Ok(Self { entries })
    }

    pub fn entries(&self) -> &[(&'a PayloadId, &'a [u8])] {
        &self.entries
    }
}

/// A hosted guest's endpoint: it alone can prepare a body for a pairing bundle,
/// so the wrong connection cannot compile its way into one.
pub struct HostedEndpoint(Arc<dyn HostedOutput>);
impl HostedEndpoint {
    pub fn new(output: impl HostedOutput + 'static) -> Self {
        Self(Arc::new(output))
    }
    pub fn shared(output: Arc<dyn HostedOutput>) -> Self {
        Self(output)
    }
    pub fn transport(&self) -> &Arc<Transport> {
        self.0.transport()
    }
    /// Reserve a reply and keep its prepaid credit inside the pairing body.
    pub fn prepare_pairing(
        &self,
        epoch: &Arc<Epoch>,
        id: &PayloadId,
        bytes: PayloadBytes,
    ) -> Result<Arc<PairingPayload>, PayloadSendError> {
        #[cfg(any(test, feature = "test-payload-probe"))]
        super::staging_probe::capture(&id.0, &self.endpoint());
        epoch.can_send(id)?;
        let limit = sunrise_protocol::packets::custom_payload::CLIENTBOUND_LIMIT;
        if epoch.peer.local.is_raw(&id.0) && bytes.0.len() > limit {
            return Err(PayloadSendError::PayloadTooLarge {
                id: id.clone(),
                size: bytes.0.len() as u64,
                limit: limit as u64,
            });
        }
        let len = encoded_len(epoch.phase, self.0.side(), id, bytes.0.len());
        let admission = self.0.admit_hosted(epoch.phase, id)?;
        preflight(admission.framing(), admission.capacity(), len, id)?;
        let body = encode(epoch.phase, self.0.side(), id, bytes);
        Ok(admission
            .prepare_hosted(body, id)?
            .into_pairing(epoch.clone()))
    }
    /// The shared endpoint a delivery carries.
    pub fn endpoint(&self) -> Endpoint {
        Endpoint::shared(self.0.clone())
    }
}
impl Endpoint {
    /// Wrap one write side. A connection builds its output once and hands it to
    /// [`Endpoint::shared`] for every delivery, so a delivery allocates nothing.
    pub fn new(output: impl Output + 'static) -> Self {
        Self::shared(Arc::new(output))
    }
    /// Wrap an output the physical connection already owns and shares.
    pub fn shared(output: Arc<dyn Output>) -> Self {
        Self {
            output,
            session: None,
        }
    }
    /// A hosted guest's play connection.
    pub fn server(output: impl Output + 'static) -> Self {
        Self::new(output)
    }
    /// A hosted guest's shared play connection.
    pub fn shared_server(output: Arc<dyn Output>) -> Self {
        Self::shared(output)
    }
    /// A hosted guest's configuration connection, with the task session it finishes.
    pub fn configuration(
        output: impl Output + 'static,
        session: Option<Weak<dyn ConfigurationTask>>,
    ) -> Self {
        Self::shared_configuration(Arc::new(output), session)
    }
    /// A hosted guest's configuration connection over an output it already owns.
    pub fn shared_configuration(
        output: Arc<dyn Output>,
        session: Option<Weak<dyn ConfigurationTask>>,
    ) -> Self {
        Self { output, session }
    }
    pub fn configuration_session(&self) -> Option<&Weak<dyn ConfigurationTask>> {
        self.session.as_ref()
    }
    pub fn side(&self) -> Side {
        self.output.side()
    }
    pub fn transport(&self) -> &Arc<Transport> {
        self.output.transport()
    }
    #[cfg(any(test, feature = "test-payload-probe"))]
    pub(super) fn observation(&self) -> Observation {
        Observation {
            transport: Arc::downgrade(self.transport()),
            side: self.side(),
            diagnostics: self.output.diagnostics(),
        }
    }
    /// Peer authority is checked before bytes are copied. Publication belongs to the root.
    pub fn prepare(
        &self,
        epoch: &Arc<Epoch>,
        id: &PayloadId,
        bytes: PayloadBytes,
    ) -> Result<Prepared, PayloadSendError> {
        #[cfg(any(test, feature = "test-payload-probe"))]
        super::staging_probe::capture(&id.0, self);
        epoch.can_send(id)?;
        // A raw channel keeps vanilla's clientbound custom-payload limit, by name.
        let limit = sunrise_protocol::packets::custom_payload::CLIENTBOUND_LIMIT;
        if epoch.peer.local.is_raw(&id.0) && bytes.0.len() > limit {
            return Err(PayloadSendError::PayloadTooLarge {
                id: id.clone(),
                size: bytes.0.len() as u64,
                limit: limit as u64,
            });
        }
        let len = encoded_len(epoch.phase, self.side(), id, bytes.0.len());
        if epoch.peer.local.has_droppable()
            && let Some(counters) = epoch.peer.local.droppable(&id.0)
        {
            return self.prepare_droppable(epoch, id, bytes, len, counters);
        }
        let admission = self.output.admit(epoch.phase, id)?;
        preflight(admission.framing(), admission.capacity(), len, id)?;
        let body = encode(epoch.phase, self.side(), id, bytes);
        admission.prepare(body, id).map(Prepared::Frame)
    }
    /// Prepare a whole validated clientbound play bundle (`ClientboundBundlePacket`) atomically.
    ///
    /// Empty bundles are allowed; sends outside play return [`PayloadSendError::WrongProtocol`];
    /// `Droppable` channels return [`PayloadSendError::DroppableInBundle`]. No partial bundle is
    /// ever queued. Entry count and typed tokens were already checked by [`ValidatedBundle::validate`].
    pub fn prepare_bundle(
        &self,
        epoch: &Arc<Epoch>,
        bundle: &ValidatedBundle<'_>,
    ) -> Result<Prepared, PayloadSendError> {
        let entries = bundle.entries();
        if !epoch.active() {
            return Err(PayloadSendError::StaleEpoch);
        }
        #[cfg(any(test, feature = "test-payload-probe"))]
        if let Some((id, _)) = entries.first() {
            super::staging_probe::capture(&id.0, self);
        }
        let first_id = entries
            .first()
            .map(|&(id, _)| id.clone())
            .unwrap_or_else(|| PayloadId("minecraft:bundle_delimiter".into()));
        if epoch.phase != Phase::Play {
            return Err(PayloadSendError::WrongProtocol(first_id));
        }
        if self.side() != Side::Server {
            return Err(PayloadSendError::WrongDirection(first_id));
        }
        let raw_limit = sunrise_protocol::packets::custom_payload::CLIENTBOUND_LIMIT;
        for &(id, bytes) in entries {
            epoch.can_send(id)?;
            if epoch.peer.local.has_droppable() && epoch.peer.local.droppable(&id.0).is_some() {
                return Err(PayloadSendError::DroppableInBundle(id.clone()));
            }
            if epoch.peer.local.is_raw(&id.0) && bytes.len() > raw_limit {
                return Err(PayloadSendError::PayloadTooLarge {
                    id: id.clone(),
                    size: bytes.len() as u64,
                    limit: raw_limit as u64,
                });
            }
        }
        let admission = self.output.admit(epoch.phase, &first_id)?;
        let framing = admission.framing();
        let capacity = admission.capacity();
        let delimiter = sunrise_protocol::packets::play::Clientbound::BundleDelimiter(
            sunrise_protocol::packets::Empty,
        )
        .encode();
        let mut total_len = delimiter
            .len()
            .checked_mul(2)
            .ok_or(PayloadSendError::Backpressure)?;
        for &(id, bytes) in entries {
            let len = encoded_len(Phase::Play, Side::Server, id, bytes.len());
            preflight(framing, capacity, len, id)?;
            total_len = total_len
                .checked_add(len)
                .ok_or(PayloadSendError::Backpressure)?;
        }
        if total_len > capacity {
            return Err(PayloadSendError::Backpressure);
        }
        let mut encoded = Vec::with_capacity(entries.len());
        for &(id, bytes) in entries {
            encoded.push((
                id,
                encode(Phase::Play, Side::Server, id, PayloadBytes(bytes.to_vec())),
            ));
        }
        admission
            .prepare_bundle(delimiter, encoded)
            .map(Prepared::Frame)
    }
    /// Validate a list of clientbound play packets and prepare it as one atomic enqueue.
    /// Allowlist: only presentation packets are accepted. Budgets run before decode.
    /// The reservation is atomic enqueue, not delivery.
    pub fn prepare_packets(
        &self,
        epoch: &Arc<Epoch>,
        packets: &[ClientboundPlayPacket],
        bundle: bool,
    ) -> Result<Prepared, SendPacketsError> {
        if packets.len() > PACKET_BUNDLE_LIMIT {
            return Err(SendPacketsError::ListTooLong { len: packets.len() });
        }
        if self.side() != Side::Server {
            return Err(SendPacketsError::Client);
        }
        if !epoch.active() || epoch.phase != Phase::Play {
            return Err(SendPacketsError::NoConnection);
        }
        if packets.is_empty() {
            return Ok(Prepared::Frame(Box::new(EmptyPrepared)));
        }
        let admission = self
            .output
            .admit(epoch.phase, &PayloadId(packets[0].id.to_string()))
            .map_err(|error| map_send_error(error, 0))?;
        check_packet_budgets(admission.framing(), admission.capacity(), packets, bundle)?;
        let encoded = validate_packets(&|channel| epoch.peer.local.owns(channel), packets)?;
        let delimiter = (bundle && encoded.len() >= 2).then(|| {
            sunrise_protocol::packets::play::Clientbound::BundleDelimiter(
                sunrise_protocol::packets::Empty,
            )
            .encode()
        });
        admission
            .prepare_packets(
                delimiter,
                encoded
                    .into_iter()
                    .enumerate()
                    .map(|(i, (id, body))| (i, id, body))
                    .collect(),
            )
            .map(Prepared::Frame)
            .map_err(|(index, error)| map_send_error(error, index))
    }
    /// A `Droppable` send takes no reservation: it is bounded by its own queue. Frame limits
    /// still refuse here, so no waiting send can fail framing later.
    fn prepare_droppable(
        &self,
        epoch: &Arc<Epoch>,
        id: &PayloadId,
        bytes: PayloadBytes,
        len: usize,
        counters: &Arc<mod_api::__private::game::DropCounters>,
    ) -> Result<Prepared, PayloadSendError> {
        let admission = self.output.admit(epoch.phase, id)?;
        if !admission.accepts_packets() {
            return Err(PayloadSendError::Disconnected);
        }
        preflight(admission.framing(), usize::MAX, len, id)?;
        let queue = self
            .transport()
            .connection
            .as_ref()
            .and_then(|connection| connection.droppable())
            .ok_or(PayloadSendError::Disconnected)?;
        Ok(Prepared::Droppable(
            queue.clone(),
            counters.clone(),
            encode(epoch.phase, self.side(), id, bytes),
        ))
    }
    /// A failure closes this physical connection only; a client reason joins its ordered events.
    pub fn disconnect(&self, reason: Text) {
        let reason = crate::api_text::to_serialized_engine(&reason).unwrap_or_else(|error| {
            crate::text::Text::tr(
                "disconnect.genericReason",
                &[&format!("invalid payload disconnect reason: {error:?}")],
            )
        });
        self.transport().close();
        self.output.disconnect(&reason);
    }
}
fn check_packet_budgets(
    framing: Framing,
    capacity: usize,
    packets: &[ClientboundPlayPacket],
    bundle: bool,
) -> Result<(), SendPacketsError> {
    let mut aggregate: usize = if bundle && packets.len() >= 2 { 4 } else { 0 };
    for (index, packet) in packets.iter().enumerate() {
        let id = match packet.id.namespace() {
            "minecraft" => sunrise_protocol::ids::play::clientbound::NAMES
                .iter()
                .position(|name| *name == packet.id.path()),
            _ => None,
        };
        let id_len = match id {
            Some(position) if position < 128 => 1,
            Some(_) => 2,
            None => 5,
        };
        let encoded = packet
            .body
            .len()
            .checked_add(id_len)
            .ok_or(SendPacketsError::Backpressure)?;
        preflight(
            framing,
            capacity,
            encoded,
            &PayloadId(packet.id.to_string()),
        )
        .map_err(|error| map_send_error(error, index))?;
        aggregate = aggregate
            .checked_add(encoded)
            .ok_or(SendPacketsError::Backpressure)?;
    }
    if aggregate > capacity {
        return Err(SendPacketsError::Backpressure);
    }
    Ok(())
}

fn preflight(
    framing: Framing,
    capacity: usize,
    len: usize,
    id: &PayloadId,
) -> Result<(), PayloadSendError> {
    let frame_limit = match framing {
        Framing::Memory => None,
        Framing::Network(None) => Some((PayloadFrameStage::Encoded, frame::MAX_FRAME)),
        Framing::Network(Some(_)) => {
            Some((PayloadFrameStage::Uncompressed, frame::MAX_UNCOMPRESSED))
        }
    };
    if let Some((stage, limit)) = frame_limit
        && len > limit
    {
        return Err(PayloadSendError::FrameTooLarge {
            id: id.clone(),
            stage,
            size: len as u64,
            limit: limit as u64,
        });
    }
    if len > capacity {
        return Err(PayloadSendError::Backpressure);
    }
    Ok(())
}

/// Vanilla's per-bundle packet limit (`BundlerInfo.BUNDLE_SIZE_LIMIT`).
pub const PACKET_BUNDLE_LIMIT: usize = 4096;

/// The reservation for an accepted empty packet list: publishes nothing.
struct EmptyPrepared;
impl PreparedSend for EmptyPrepared {
    fn publish(self: Box<Self>) -> Result<(), PayloadSendError> {
        Ok(())
    }
}

fn map_send_error(error: PayloadSendError, index: usize) -> SendPacketsError {
    match error {
        PayloadSendError::Backpressure => SendPacketsError::Backpressure,
        PayloadSendError::FrameTooLarge { size, limit, .. } => {
            SendPacketsError::FrameTooLarge { index, size, limit }
        }
        _ => SendPacketsError::NoConnection,
    }
}

/// Check every packet and return the encoded bodies (id varint plus body).
/// A body must decode completely as its named packet and re-encode to
/// exactly the submitted bytes, so a tolerant decoder dropping part of a
/// body cannot pass.
fn validate_packets(
    owns_channel: &dyn Fn(&str) -> bool,
    packets: &[ClientboundPlayPacket],
) -> Result<Vec<(PayloadId, Vec<u8>)>, SendPacketsError> {
    use sunrise_core::vanilla_bytes::Writer;
    use sunrise_protocol::{
        buf::{Codec, Ident, Reader},
        ids::play::clientbound as ids,
        packets::{custom_payload, play::Clientbound},
    };
    let mut encoded = Vec::with_capacity(packets.len());
    for (index, packet) in packets.iter().enumerate() {
        let id = match packet.id.namespace() {
            "minecraft" => ids::NAMES.iter().position(|name| *name == packet.id.path()),
            _ => None,
        }
        .ok_or_else(|| SendPacketsError::UnknownPacket {
            index,
            id: packet.id.clone(),
        })? as i32;
        if !CLIENTBOUND_PRESENTATION_PACKETS.contains(&packet.id.path()) {
            return Err(SendPacketsError::NotPresentation {
                index,
                id: packet.id.clone(),
            });
        }
        if id == ids::CUSTOM_PAYLOAD {
            let mut reader = Reader::new(&packet.body);
            let channel =
                Ident::read(&mut reader).map_err(|_| SendPacketsError::InvalidBody { index })?;
            if owns_channel(&channel) || custom_payload::is_reserved_channel(&channel) {
                return Err(SendPacketsError::ProtectedPayload {
                    index,
                    channel: PayloadId(channel),
                });
            }
            if reader.remaining() > custom_payload::CLIENTBOUND_LIMIT {
                return Err(SendPacketsError::InvalidBody { index });
            }
        } else {
            let decoded = Clientbound::decode(id, &packet.body)
                .map_err(|_| SendPacketsError::InvalidBody { index })?;
            if matches!(decoded, Clientbound::Unknown(..)) {
                return Err(SendPacketsError::UnknownPacket {
                    index,
                    id: packet.id.clone(),
                });
            }
            let reencoded = decoded
                .try_encode()
                .map_err(|_| SendPacketsError::InvalidBody { index })?;
            let mut expected = Writer::new();
            expected.varint(id);
            expected.bytes(&packet.body);
            if reencoded != expected.data {
                return Err(SendPacketsError::InvalidBody { index });
            }
        }
        let mut body = Writer::new();
        body.varint(id);
        body.bytes(&packet.body);
        encoded.push((PayloadId(packet.id.to_string()), body.data));
    }
    Ok(encoded)
}

#[cfg(test)]
mod packet_list_tests {
    use super::*;
    use mod_api::Identifier;

    fn packet(name: &str, body: Vec<u8>) -> ClientboundPlayPacket {
        ClientboundPlayPacket::new(Identifier::parse(name).unwrap(), body)
    }
    fn no_own(_: &str) -> bool {
        false
    }
    /// `minecraft:clear_titles` carries one boolean byte.
    fn clear_titles() -> ClientboundPlayPacket {
        packet("minecraft:clear_titles", vec![1])
    }

    #[test]
    fn valid_list_encodes_in_order() {
        let encoded = validate_packets(&no_own, &[clear_titles(), clear_titles()]).unwrap();
        assert_eq!(encoded.len(), 2);
        assert!(encoded.iter().all(|(_, body)| body.ends_with(&[1])));
    }

    #[test]
    fn not_presentation_packet_refuses_whole_list_at_its_index() {
        let list = [clear_titles(), packet("minecraft:transfer", Vec::new())];
        assert!(matches!(
            validate_packets(&no_own, &list).unwrap_err(),
            SendPacketsError::NotPresentation { index: 1, id } if id.path() == "transfer"
        ));
        for name in [
            "minecraft:bundle_delimiter",
            "minecraft:start_configuration",
            "minecraft:disconnect",
            "minecraft:keep_alive",
            "minecraft:login",
            "minecraft:respawn",
            "minecraft:set_entity_data",
        ] {
            assert!(matches!(
                validate_packets(&no_own, &[packet(name, Vec::new())]).unwrap_err(),
                SendPacketsError::NotPresentation { index: 0, id } if id.path() == name.strip_prefix("minecraft:").unwrap()
            ));
        }
    }

    #[test]
    fn unknown_and_non_minecraft_packets_refuse() {
        for name in ["minecraft:no_such_packet", "example:clear_titles"] {
            assert!(matches!(
                validate_packets(&no_own, &[packet(name, Vec::new())]).unwrap_err(),
                SendPacketsError::UnknownPacket { index: 0, .. }
            ));
        }
    }

    #[test]
    fn packet_budget_refuses_oversized_and_aggregate() {
        let oversized = [
            clear_titles(),
            packet("minecraft:clear_titles", vec![0; 3_000_000]),
        ];
        assert!(matches!(
            check_packet_budgets(Framing::Network(None), usize::MAX, &oversized, false),
            Err(SendPacketsError::FrameTooLarge { index: 1, .. })
        ));
        let aggregate = [
            packet("minecraft:clear_titles", vec![0; 600]),
            packet("minecraft:clear_titles", vec![0; 600]),
        ];
        assert_eq!(
            check_packet_budgets(Framing::Memory, 1000, &aggregate, false),
            Err(SendPacketsError::Backpressure)
        );
    }

    #[test]
    fn truncated_and_overlong_bodies_refuse_as_invalid() {
        // Missing the boolean, and a boolean plus a trailing byte.
        for body in [Vec::new(), vec![1, 0]] {
            assert_eq!(
                validate_packets(&no_own, &[packet("minecraft:clear_titles", body)]).unwrap_err(),
                SendPacketsError::InvalidBody { index: 0 }
            );
        }
    }

    #[test]
    fn protected_custom_payload_channel_refuses() {
        // Channel identifier "sunrise:perf" is engine-reserved; body is the
        // length-prefixed identifier plus no payload.
        let mut body = vec![12];
        body.extend_from_slice(b"sunrise:perf");
        assert!(matches!(
            validate_packets(&no_own, &[packet("minecraft:custom_payload", body)]).unwrap_err(),
            SendPacketsError::ProtectedPayload { index: 0, .. }
        ));
    }
}
