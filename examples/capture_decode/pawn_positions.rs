//! Offline walking observations from one scoped peer's timed UDP datagrams.
use std::{
    collections::VecDeque,
    ffi::OsStr,
    fs::{self, File},
    io::{Read, Write},
    net::SocketAddrV4,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use icarus_bevy::experimental::{
    actor_channel::{
        GuidKind, guid_kind, read_actor_bunch_body, read_export_prefix, read_must_be_mapped_guids,
    },
    character_move::{MOVEMENT_MODE_WALKING, move_response_codec, read_pawn_bunch_moves},
    handshake::{LegacyHandshake, decode, initial_request},
    packet::{Bunch, Name, Payload, RELIABLE_SEQUENCE_LIMIT, Receiver},
    packet_lab::client_cookie_seeds,
    release::ENGINE_NETWORK_VERSION,
    rep_layout::RepLayoutCodec,
    sequencing::{
        PartialBunchReassembler, PartialReceive, RELIABLE_HALF_RANGE, SEQUENCE_MASK,
        reconstruct_reliable_sequence,
    },
    session_open::ACTOR_CHANNEL_NAME_INDEX,
};
use icarus_bevy::{config::NetworkConfig, network::release_profile};
use rustix::fs::{CWD, Mode, OFlags, ResolveFlags, openat2};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{
    InboundDatagram, InboundFrame, InboundLimits, MAX_CHANNELS, Options, decode_hex,
    read_inbound_datagrams, read_inbound_frame,
    selected_visibility_cli::{open_private_files, open_private_input},
};

const MAX_SCOPE_BYTES: usize = 4096;
const PAWN_CLASS: &str = "Default__BP_IcarusPlayerCharacterSurvival_C";

/// Match the case tools' primary checkout rule using the build checkout's
/// Git metadata. The operator's cwd and environment have no role.
pub(super) fn primary_work(checkout: &Path) -> Result<PathBuf> {
    let git = checkout.join(".git");
    let metadata = fs::symlink_metadata(&git).context("missing checkout Git metadata")?;
    if metadata.is_dir() {
        return Ok(checkout.join("work"));
    }

    let admin = read_git_path(&git, b"gitdir: ")?;
    let common = read_git_path(&admin.join("commondir"), b"")?
        .canonicalize()
        .context("invalid common Git directory")?;
    let backlink = read_git_path(&admin.join("gitdir"), b"")?
        .canonicalize()
        .context("invalid linked checkout backlink")?;
    let admin = admin
        .canonicalize()
        .context("invalid linked checkout Git directory")?;
    let expected_worktrees = common.join("worktrees");
    ensure!(
        common.file_name() == Some(OsStr::new(".git"))
            && admin.parent() == Some(expected_worktrees.as_path())
            && backlink == git.canonicalize().context("invalid checkout Git file")?,
        "linked Git worktree has no verified primary checkout"
    );
    Ok(common
        .parent()
        .context("missing primary checkout")?
        .join("work"))
}

fn read_git_path(file: &Path, prefix: &[u8]) -> Result<PathBuf> {
    const LIMIT: u64 = 8192;
    let fd = openat2(
        CWD,
        file,
        OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
        ResolveFlags::NO_SYMLINKS,
    )
    .context("cannot open linked checkout metadata")?;
    let input = File::from(fd);
    ensure!(
        input.metadata()?.is_file(),
        "invalid linked checkout metadata file"
    );
    let mut bytes = Vec::new();
    input.take(LIMIT + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= LIMIT,
        "oversized linked checkout metadata"
    );
    let path = bytes
        .strip_prefix(prefix)
        .map(|line| line.strip_suffix(b"\n").unwrap_or(line))
        .filter(|line| !line.is_empty() && !line.contains(&0) && !line.contains(&b'\n'))
        .context("invalid linked checkout metadata path")?;
    Ok(file
        .parent()
        .context("missing Git metadata parent")?
        .join(OsStr::from_bytes(path)))
}

/// The importer omits endpoints and absolute time. The operator binds them
/// to these exact bytes and identifies the observed possession separately.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Scope {
    client: SocketAddrV4,
    server: SocketAddrV4,
    capture_epoch_unix_ms: u64,
    datagrams_sha256: String,
    server_build: u64,
    pawn_channel: u32,
    pawn_actor_guid: u32,
    open_datagram: usize,
    possession_datagram: usize,
    last_possessed_datagram: usize,
    ownership_evidence: String,
}

#[derive(Serialize)]
struct Position {
    datagram: usize,
    elapsed_ms: u64,
    unix_ms: u64,
    move_timestamp: f32,
    position_cm: [f64; 3],
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PawnChannel {
    Unopened,
    Opening(u32),
    Open,
}

// Request, challenge, response and acknowledgement precede sequenced data.
const HANDSHAKE_DATAGRAMS: usize = 4;

enum Handshake {
    Request,
    Challenge,
    Response(LegacyHandshake),
    Acknowledgement(LegacyHandshake),
    Data([u16; 2]),
}

impl Handshake {
    // The short normal exchange and sequence direction mirror the authored
    // probe and peer. Matching a cookie associates frames within the capture.
    fn advance(&self, receiver: Receiver, ms: u64, bytes: &[u8]) -> Result<Self> {
        if matches!(self, Self::Request) {
            ensure!(
                ms == 0 && receiver == Receiver::Server && bytes == initial_request(),
                "expected capture starting at the peer's initial request"
            );
            return Ok(Self::Challenge);
        }
        let frame =
            decode(bytes).map_err(|_| anyhow::anyhow!("incomplete stateless handshake prefix"))?;
        ensure!(!frame.restart, "restart handshake in pawn scope");
        match self {
            Self::Challenge if receiver == Receiver::Client && frame.timestamp > 0.0 => {
                Ok(Self::Response(frame))
            }
            Self::Response(challenge) if receiver == Receiver::Server && &frame == challenge => {
                Ok(Self::Acknowledgement(frame))
            }
            Self::Acknowledgement(challenge)
                if receiver == Receiver::Client
                    && frame.timestamp == -1.0
                    && frame.secret_id
                    && frame.cookie == challenge.cookie =>
            {
                let (server_to_client, client_to_server) = client_cookie_seeds(&frame.cookie);
                Ok(Self::Data([client_to_server, server_to_client]))
            }
            _ => bail!("stateless handshake direction or contents do not match"),
        }
    }
}

struct Decoder<'a> {
    scope: &'a Scope,
    limits: &'a InboundLimits,
    codec: RepLayoutCodec,
    handshake: Handshake,
    channel: PawnChannel,
    prior_channel_open: bool,
    opening: PartialBunchReassembler,
    server_reliables: VecDeque<Bunch>,
    possession_anchor_seen: bool,
    observation_end_seen: bool,
    selected_bunches: usize,
    positions: usize,
    report: Vec<u8>,
}

impl Decoder<'_> {
    fn feed(&mut self, datagram: InboundDatagram<'_>) -> Result<()> {
        let InboundDatagram {
            ordinal,
            ms,
            receiver,
            bytes,
        } = datagram;
        let Handshake::Data(next_sequences) = &mut self.handshake else {
            self.handshake = self.handshake.advance(receiver, ms, bytes)?;
            return Ok(());
        };
        let packet = match read_inbound_frame(bytes, receiver, self.codec.actor.order) {
            Ok(InboundFrame::Data(packet)) => packet,
            Ok(InboundFrame::StatelessHandshake) => bail!("stateless frame after handshake"),
            Ok(InboundFrame::SteamAuth) => return Ok(()),
            Err(_) => bail!("unframed datagram in pawn scope"),
        };
        let next = &mut next_sequences[usize::from(receiver == Receiver::Client)];
        ensure!(
            packet.header.sequence == *next,
            "packet sequence gap, duplicate or reordering from handshake seed in pawn scope"
        );
        *next = (*next + 1) & SEQUENCE_MASK;

        let carries_bunch = !packet.bunches.is_empty();
        for bunch in packet.bunches {
            let channel = bunch.header.channel_index;
            let selected_index = channel == self.scope.pawn_channel;
            let in_lifetime = ordinal >= self.scope.open_datagram;
            if selected_index
                && receiver == Receiver::Client
                && bunch.header.reliable
                && self.server_resend(&bunch)?
            {
                continue;
            }
            ensure!(
                !bunch.header.close || (channel != 0 && !(selected_index && in_lifetime)),
                "pawn or connection closed during observation"
            );
            if selected_index {
                if in_lifetime {
                    ensure!(
                        !self.prior_channel_open,
                        "previous pawn channel lifetime still open"
                    );
                    self.selected(ordinal, ms, receiver, bunch)?;
                } else if receiver == Receiver::Client {
                    if bunch.header.open {
                        self.prior_channel_open = true;
                    }
                    if bunch.header.close {
                        self.prior_channel_open = false;
                    }
                }
            }
        }
        if ordinal == self.scope.possession_datagram {
            // This establishes only the transport anchor. The operator's
            // receipt establishes this packet's possession semantics.
            ensure!(
                receiver == Receiver::Client && carries_bunch && self.channel == PawnChannel::Open,
                "possession anchor must carry S2C bunch data while the pawn channel is open"
            );
            self.possession_anchor_seen = true;
        }
        if ordinal == self.scope.last_possessed_datagram {
            ensure!(
                self.channel == PawnChannel::Open,
                "pawn closed during observation"
            );
            self.observation_end_seen = true;
        }
        Ok(())
    }

    /// Classify each server reliable on this channel before applying lifetime
    /// transitions. A 10-bit sequence distinguishes only half a cycle of history.
    fn server_resend(&mut self, bunch: &Bunch) -> Result<bool> {
        let raw = bunch
            .header
            .reliable_sequence_raw
            .context("missing pawn reliable sequence")?;
        if let Some(last) = self
            .server_reliables
            .back()
            .and_then(|b| b.header.reliable_sequence_raw)
        {
            let distance = reconstruct_reliable_sequence(raw, last)? - i64::from(last);
            if distance <= 0 {
                let age = usize::try_from(-distance)?;
                ensure!(
                    self.server_reliables.iter().rev().nth(age) == Some(bunch),
                    "unexpected or ambiguous pawn channel opening or reliable retransmission"
                );
                return Ok(true);
            }
            ensure!(distance == 1, "pawn channel reliable sequence gap");
        }
        if self.server_reliables.len() == RELIABLE_HALF_RANGE as usize {
            self.server_reliables.pop_front();
        }
        self.server_reliables.push_back(bunch.clone());
        Ok(false)
    }

    fn selected(
        &mut self,
        ordinal: usize,
        ms: u64,
        receiver: Receiver,
        bunch: Bunch,
    ) -> Result<()> {
        let header = &bunch.header;
        if header.open {
            ensure!(
                self.channel == PawnChannel::Unopened
                    && ordinal == self.scope.open_datagram
                    && receiver == Receiver::Client
                    && header.channel_name == Some(Name::Hardcoded(ACTOR_CHANNEL_NAME_INDEX))
                    && header.reliable
                    && !header.close
                    && (!header.partial || header.partial_initial),
                "unexpected or ambiguous pawn channel opening"
            );
            if !header.partial {
                self.check_actor_open(&bunch)?;
                self.channel = PawnChannel::Open;
                return Ok(());
            }
            let raw = header
                .reliable_sequence_raw
                .context("missing pawn open sequence")?;
            return self.opening_part(raw, bunch);
        }
        match self.channel {
            PawnChannel::Unopened => bail!("pawn channel traffic before selected opening"),
            PawnChannel::Opening(previous) if receiver == Receiver::Client && header.reliable => {
                let expected = previous + 1;
                ensure!(
                    header.partial
                        && !header.partial_initial
                        && header.reliable_sequence_raw == Some(expected % RELIABLE_SEQUENCE_LIMIT),
                    "ambiguous pawn opening fragments"
                );
                return self.opening_part(expected, bunch);
            }
            _ => {}
        }
        if receiver == Receiver::Server && ordinal > self.scope.possession_datagram {
            self.selected_bunches += 1;
            self.observe(ordinal, ms, &bunch)?;
        }
        Ok(())
    }

    fn opening_part(&mut self, sequence: u32, bunch: Bunch) -> Result<()> {
        ensure!(
            self.opening
                .parts_in_progress()
                .is_none_or(|parts| parts < self.limits.max_partial_parts),
            "pawn opening exceeds fragment limit"
        );
        let empty = Payload::from_writer(Default::default());
        let payload = if bunch.header.has_package_map_exports {
            let mut reader = bunch.payload.reader();
            read_export_prefix(&mut reader, &self.codec.actor)
                .map_err(|_| anyhow::anyhow!("malformed pawn opening export prefix"))?;
            ensure!(
                reader.at_end(),
                "pawn opening export fragment has trailing bits"
            );
            &empty
        } else {
            &bunch.payload
        };
        let result = self
            .opening
            .receive_part(
                i64::from(sequence),
                &bunch.header,
                payload,
                Some(self.limits.max_partial_bytes),
            )
            .map_err(|_| anyhow::anyhow!("malformed pawn opening fragments"))?;
        self.channel = match result {
            PartialReceive::Incomplete { .. } => PawnChannel::Opening(sequence),
            PartialReceive::Complete { bunch, .. } => {
                self.check_actor_open(&bunch)?;
                PawnChannel::Open
            }
            _ => bail!("incomplete pawn opening"),
        };
        Ok(())
    }

    fn check_actor_open(&self, bunch: &Bunch) -> Result<()> {
        let mut reader = bunch.payload.reader();
        let codec = &self.codec.actor;
        if bunch.header.has_package_map_exports {
            read_export_prefix(&mut reader, codec)
                .map_err(|_| anyhow::anyhow!("malformed pawn opening export prefix"))?;
        }
        if bunch.header.has_must_be_mapped_guids {
            read_must_be_mapped_guids(&mut reader, codec)
                .map_err(|_| anyhow::anyhow!("malformed pawn opening must-map prefix"))?;
        }
        // The actor-body reader starts with read_spawn and bounds the rest
        // of the body. The caller still establishes the archetype's class.
        let body = read_actor_bunch_body(&mut reader, true, codec)
            .map_err(|_| anyhow::anyhow!("malformed pawn actor opening"))?;
        ensure!(
            body.spawn.is_some_and(|spawn| {
                spawn.actor.guid == self.scope.pawn_actor_guid
                    && spawn
                        .dynamic
                        .is_some_and(|details| details.archetype.guid != 0)
            }),
            "pawn opening does not match the scoped dynamic actor"
        );
        Ok(())
    }

    fn observe(&mut self, ordinal: usize, ms: u64, bunch: &Bunch) -> Result<()> {
        let header = &bunch.header;
        if header.control
            || header.reliable
            || header.partial
            || header.paused
            || header.has_package_map_exports
            || header.has_must_be_mapped_guids
        {
            return Ok(());
        }
        let Ok(moves) = read_pawn_bunch_moves(&mut bunch.payload.reader(), &self.codec) else {
            return Ok(());
        };
        let [Ok(packed)] = moves.as_slice() else {
            return Ok(());
        };
        let new = &packed.new;
        let timestamp = new.fields.timestamp;
        if new.base.is_some()
            || new.bone.is_some()
            || new.movement_mode() != MOVEMENT_MODE_WALKING
            || !timestamp.is_finite()
            || timestamp < 0.0
        {
            return Ok(());
        }
        let mut row = serde_json::to_vec(&Position {
            datagram: ordinal,
            elapsed_ms: ms,
            unix_ms: self
                .scope
                .capture_epoch_unix_ms
                .checked_add(ms)
                .context("capture timestamp overflow")?,
            move_timestamp: timestamp,
            position_cm: new.fields.location_cm(),
        })?;
        row.push(b'\n');
        ensure!(
            self.positions < self.limits.max_output_rows
                && row.len()
                    <= self
                        .limits
                        .max_output_bytes
                        .saturating_sub(self.report.len()),
            "pawn position report exceeds its limits"
        );
        self.report.extend(row);
        self.positions += 1;
        Ok(())
    }
}

pub(super) fn run(options: &Options, work_root: &Path, scope_path: &Path) -> Result<Value> {
    let mut scope_bytes = Vec::new();
    open_private_input(scope_path, work_root, MAX_SCOPE_BYTES)
        .map_err(|error| anyhow::anyhow!("pawn position scope file: {error:?}"))?
        .take((MAX_SCOPE_BYTES + 1) as u64)
        .read_to_end(&mut scope_bytes)?;
    ensure!(
        scope_bytes.len() <= MAX_SCOPE_BYTES,
        "pawn position scope too large"
    );
    let scope: Scope = serde_json::from_slice(&scope_bytes)
        .map_err(|_| anyhow::anyhow!("invalid pawn position scope JSON"))?;
    let limits = InboundLimits::default();
    ensure!(
        scope.client != scope.server
            && scope.client.port() != 0
            && scope.server.port() != 0
            && !scope.client.ip().is_unspecified()
            && !scope.server.ip().is_unspecified()
            && scope.capture_epoch_unix_ms > 0
            && (1..MAX_CHANNELS).contains(&scope.pawn_channel)
            && guid_kind(scope.pawn_actor_guid) == GuidKind::Dynamic
            && scope.open_datagram > HANDSHAKE_DATAGRAMS
            && scope.possession_datagram >= scope.open_datagram
            && scope.last_possessed_datagram > scope.possession_datagram
            && scope.last_possessed_datagram <= limits.max_datagrams
            && !scope.ownership_evidence.trim().is_empty()
            && scope.ownership_evidence.len() <= 256,
        "invalid peer epoch, pawn lifetime or ownership evidence binding"
    );
    ensure!(
        scope.datagrams_sha256.len() == 64
            && scope
                .datagrams_sha256
                .bytes()
                .all(|b| b.is_ascii_hexdigit()),
        "invalid scope datagram SHA-256"
    );
    let input_digest: [u8; 32] = decode_hex(&scope.datagrams_sha256)?
        .try_into()
        .map_err(|_| anyhow::anyhow!("invalid scope datagram SHA-256"))?;
    let engine = options
        .engine_net_version
        .context("missing engine net version")?;
    let order = options.byte_order.context("missing byte order")?.archive();
    let profile = release_profile(&NetworkConfig {
        release_profile: options.release_profile.clone(),
        ..Default::default()
    })
    .map_err(|_| anyhow::anyhow!("invalid pawn position release profile"))?
    .context("missing release profile")?;
    ensure!(
        engine == ENGINE_NETWORK_VERSION
            && engine == profile.engine_network_version
            && scope.server_build == profile.pin.build_id
            && profile
                .pawn
                .as_ref()
                .and_then(|pawn| pawn.archetype.first())
                .is_some_and(|leaf| leaf.path == PAWN_CLASS),
        "profile does not bind the scoped build, survival pawn and engine net version"
    );
    let (input, mut output) = open_private_files(
        &options.input,
        &options.detail,
        work_root,
        limits.max_file_bytes,
        || {},
    )
    .map_err(|error| anyhow::anyhow!("pawn position capture file: {error:?}"))?;
    let mut decoder = Decoder {
        scope: &scope,
        limits: &limits,
        codec: move_response_codec(engine, order),
        handshake: Handshake::Request,
        channel: PawnChannel::Unopened,
        prior_channel_open: false,
        opening: PartialBunchReassembler::new(),
        server_reliables: VecDeque::new(),
        possession_anchor_seen: false,
        observation_end_seen: false,
        selected_bunches: 0,
        positions: 0,
        report: Vec::new(),
    };
    let (_, digest) = read_inbound_datagrams(
        input,
        &limits,
        Some(scope.last_possessed_datagram),
        |datagram| decoder.feed(datagram),
    )?;
    ensure!(
        digest == Some(input_digest),
        "datagram input does not match scoped SHA-256"
    );
    ensure!(
        decoder.possession_anchor_seen && decoder.observation_end_seen,
        "bound pawn observation is incomplete"
    );
    ensure!(
        decoder.positions > 0,
        "no eligible walking position in bound observation"
    );
    output.write_all(&decoder.report)?;
    output.sync_all()?;
    Ok(json!({
        "mode": "pawn_positions", "positions": decoder.positions,
        "selected_bunches": decoder.selected_bunches,
        "skipped_bunches": decoder.selected_bunches - decoder.positions,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pawn_scope_work_root_follows_verified_linked_checkout_metadata() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let primary = temp.path().join("primary");
        let linked = temp.path().join("linked checkout");
        let admin = primary.join(".git/worktrees/linked");
        fs::create_dir_all(&admin)?;
        fs::create_dir(&linked)?;
        assert_eq!(primary_work(&primary)?, primary.join("work"));
        assert!(primary_work(&linked).is_err());

        fs::write(
            linked.join(".git"),
            "gitdir: ../primary/.git/worktrees/linked\n",
        )?;
        fs::write(admin.join("commondir"), "../..\n")?;
        fs::write(admin.join("gitdir"), "../../../../linked checkout/.git\n")?;
        assert_eq!(primary_work(&linked)?, primary.join("work"));

        fs::write(admin.join("gitdir"), "../../HEAD\n")?;
        fs::write(primary.join(".git/HEAD"), "ref: refs/heads/main\n")?;
        assert!(primary_work(&linked).is_err());
        fs::remove_file(admin.join("commondir"))?;
        assert!(primary_work(&linked).is_err());
        Ok(())
    }
}
