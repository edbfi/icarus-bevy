//! Native composition of the server's first post-Join NetGUID exports.
//!
//! The original's first bunch after Join opens the PlayerController channel;
//! its first partial part carries an export prefix (`F-778`):
//!
//! - the archetype (`Default__<Class>_C`, its class network checksum) with its
//!   package as outer (checksum `0`) and the null GUID above that;
//! - the level (`PersistentLevel`, world, map package), each `no_load`, `0`;
//! - every replicated component in serialization order: a dynamic GUID with
//!   its name, `no_load` and its class checksum, whose outer is the actor's
//!   dynamic GUID written without a path but with `no_load` and the bare
//!   checksum flag (`F-692`).
//!
//! GUIDs follow a deterministic policy that reproduces the capture's numbering:
//! static GUIDs are odd and assigned leaf-first along an outer chain, dynamic
//! GUIDs are even and assigned in serialization order, and a connection
//! receives a stably named object's full path once per bunch until a packet
//! carrying it is acked ([`ConnectionExports`], F-796). Identifiers and
//! checksums are caller
//! data (per release); nothing here reads original files. Checksums come from
//! [`super::class_checksum`].
use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, ensure};

use super::actor_channel::{
    ActorChannelCodec, BlockTarget, ContentBlock, DynamicSpawn, ExportPath, GuidExport, NetGuidRef,
    PlayerControllerOpenBunchBody, SpawnRecord, SpawnVector, SubObjectClass, write_export_prefix,
};
use super::control_messages::ArchiveText;
use super::packet::{BitWriter, Payload};
use super::rep_layout::{
    PropertyStream, RepCommand, RepEntry, RepLayoutCodec, RepValue, encode_rep_properties,
};

/// One segment of a static object's outer chain, leaf first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathSegment {
    pub path: String,
    /// The class network checksum for objects; `0` for packages and levels.
    pub checksum: u32,
    pub no_load: bool,
}

impl PathSegment {
    pub fn new(path: &str, checksum: u32, no_load: bool) -> Self {
        Self {
            path: path.to_owned(),
            checksum,
            no_load,
        }
    }
}

/// What a component contributes to the open body (release data, F-778).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ComponentBlock {
    /// No content block (referenced by property only).
    #[default]
    None,
    /// A stably named subobject block without properties.
    CreateOnly,
    /// A stably named subobject block with these `UActorComponent` bool handles.
    RepBools(Vec<(u32, bool)>),
}

/// A replicated component of the PlayerController, in serialization order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComponentExport {
    pub name: String,
    pub checksum: u32,
    pub block: ComponentBlock,
}

/// Release-specific identifiers for the PlayerController open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlayerControllerProfile {
    /// `Default__<Class>_C`, then its package.
    pub archetype: Vec<PathSegment>,
    /// `PersistentLevel`, the world, then the map package.
    pub level: Vec<PathSegment>,
    pub components: Vec<ComponentExport>,
}

/// Identity of a keyed actor in the driver-wide GUID cache.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ActorKey {
    /// A world actor, by its stable domain id.
    World(u64),
    /// An actor the session layer owns, such as the GameState.
    Session(u64),
    /// A saved actor, by its `IcarusActorGUID`: saved links (quest
    /// references, F-861) name actors this way, apart from domain ids.
    Saved(u64),
    /// A FLOD tile, by its position in the saved tile list (F-914).
    FlodTile(u64),
}

/// Which part of a keyed actor a dynamic GUID names.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum KeyedPart {
    Actor,
    Component(String),
    /// A runtime (class-referenced) subobject, by the caller's index.
    Subobject(u32),
}

/// Test-only count of static-key probes; a clone copies the count.
#[cfg(test)]
#[derive(Debug, Default)]
struct ProbeCount(std::sync::atomic::AtomicU64);

#[cfg(test)]
impl Clone for ProbeCount {
    fn clone(&self) -> Self {
        Self(std::sync::atomic::AtomicU64::new(
            self.0.load(std::sync::atomic::Ordering::Relaxed),
        ))
    }
}

/// Driver-wide NetGUID assignment, shared by every connection.
#[derive(Clone, Debug, Default)]
pub struct NetGuidCache {
    static_index: u32,
    dynamic_index: u32,
    statics: BTreeMap<Vec<String>, u32>,
    /// Case-folded index of `statics`: each ASCII-lowercased key and how many
    /// exact keys fold to it, kept in step with every insert and removal, so
    /// a case-insensitive lookup is one map probe.
    folded_statics: BTreeMap<Vec<String>, usize>,
    /// Static-key probes made by case-insensitive lookups, for tests.
    #[cfg(test)]
    folded_probes: ProbeCount,
    /// Static keys an owner-tagged export created
    /// ([`export_static_owned`](Self::export_static_owned)) and that no other
    /// assignment has touched since: only these may be forgotten.
    owned_statics: BTreeSet<Vec<String>>,
    /// Dynamic GUIDs of keyed world objects: an actor, one of its stably
    /// named components, or one of its runtime subobjects.
    keyed: BTreeMap<(ActorKey, KeyedPart), u32>,
    /// Bridge-only identities, separate from generic keyed actor references.
    incarnations: BTreeMap<(u64, u64), u32>,
}

/// One connection's `NetGUIDAckStatus` (F-796): a GUID's full path is sent
/// with every reference until a packet that carried it is acked, and once per
/// bunch. A GUID is not acked (absent), pending on the packet that first
/// carried its export, or acked.
/// Server 25956137 anchors (F-796): `ShouldSendFullPath` 0x14372bb10,
/// `IsNetGUIDAcked` 0x1437181b0, `NotifyBunchCommit` 0x143719b60,
/// `ReceivedAck` 0x14371e8b0 and `ReceivedNak` 0x14371e9f0.
#[derive(Clone, Debug, Default)]
pub struct ConnectionExports {
    /// Pending (`Some(packet_id)`) or acked (`None`) GUIDs.
    status: BTreeMap<u32, Option<u32>>,
    /// GUIDs exported in the bunch being composed (`ExportNetGUIDs`).
    bunch: BTreeSet<u32>,
}

impl ConnectionExports {
    pub fn new() -> Self {
        Self::default()
    }

    /// GUIDs this connection tracks as pending or acked.
    pub fn tracked_count(&self) -> usize {
        self.status.len()
    }

    /// Whether a packet carrying `guid`'s export has been acked.
    pub fn is_acked(&self, guid: u32) -> bool {
        self.status.get(&guid) == Some(&None)
    }

    /// `ShouldSendFullPath` for a stably named object: not yet acked and not
    /// already exported in the current bunch.
    fn should_send_full_path(&self, guid: u32) -> bool {
        !self.is_acked(guid) && !self.bunch.contains(&guid)
    }

    /// Start composing a new bunch (an empty `ExportNetGUIDs`).
    pub fn begin_bunch(&mut self) {
        self.bunch.clear();
    }

    /// GUIDs exported in the current bunch, ascending.
    pub fn bunch_exports(&self) -> impl Iterator<Item = u32> + '_ {
        self.bunch.iter().copied()
    }

    /// `NotifyBunchCommit`: the current bunch's exports went out in
    /// `packet_id`; a not-acked GUID becomes pending on it, a pending one
    /// keeps its first packet. Starts a new bunch.
    pub fn commit_bunch(&mut self, packet_id: u32) {
        for guid in std::mem::take(&mut self.bunch) {
            self.status.entry(guid).or_insert(Some(packet_id));
        }
    }

    /// `ReceivedAck`: GUIDs pending on `packet_id` or earlier are acked.
    /// Acks and naks must be applied in packet order.
    pub fn received_ack(&mut self, packet_id: u32) {
        for status in self.status.values_mut() {
            if matches!(status, Some(pending) if *pending <= packet_id) {
                *status = None;
            }
        }
    }

    /// `ReceivedNak`: GUIDs pending on exactly `packet_id` are not acked
    /// again, so their next reference exports them again.
    pub fn received_nak(&mut self, packet_id: u32) {
        self.status.retain(|_, status| *status != Some(packet_id));
    }

    /// Drop export receipts when the actor closes. A later open may reuse
    /// stable identities and must export those components again.
    pub(crate) fn forget(&mut self, guids: &[u32]) {
        for guid in guids {
            self.status.remove(guid);
        }
    }
}

/// GUIDs assigned while composing a PlayerController open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlayerControllerGuids {
    pub actor: u32,
    pub archetype: u32,
    pub level: u32,
    pub player_state: u32,
    pub components: Vec<u32>,
}

impl NetGuidCache {
    /// Cold composition with every assigned GUID using all five packed bytes.
    pub(crate) fn for_packet_budget() -> Self {
        Self {
            static_index: 1 << 27,
            dynamic_index: 1 << 27,
            ..Self::default()
        }
    }

    pub fn new() -> Self {
        Self::default()
    }

    /// Next dynamic GUID (even, from 2). Exhaustion leaves the cache unchanged.
    pub fn assign_dynamic(&mut self) -> Result<u32> {
        let index = self
            .dynamic_index
            .checked_add(1)
            .filter(|index| *index <= u32::MAX >> 1)
            .context("dynamic NetGUID space exhausted")?;
        self.dynamic_index = index;
        Ok(index << 1)
    }

    /// The driver-wide dynamic GUID of the world actor `key`, assigned on
    /// first use: the original gives an actor its GUID when it is first
    /// serialized, whether by its own open or by a reference from another
    /// actor's properties (the GameState's references precede the opens of
    /// the actors they name, F-794).
    pub fn actor_guid(&mut self, key: ActorKey) -> Result<u32> {
        self.keyed_guid(key, KeyedPart::Actor)
    }

    /// The driver-wide dynamic GUID of runtime subobject `index` of the keyed
    /// actor `key` (never exported: its block names its class), assigned on
    /// first use.
    pub fn subobject_guid(&mut self, key: ActorKey, index: u32) -> Result<u32> {
        self.keyed_guid(key, KeyedPart::Subobject(index))
    }

    fn keyed_guid(&mut self, key: ActorKey, part: KeyedPart) -> Result<u32> {
        let entry = (key, part);
        if let Some(guid) = self.keyed.get(&entry) {
            return Ok(*guid);
        }
        let guid = self.assign_dynamic()?;
        self.keyed.insert(entry, guid);
        Ok(guid)
    }

    /// Identity of one authored live slot incarnation. Generic actor-reference
    /// composition cannot name these identities through `ActorKey`.
    pub(crate) fn incarnation_guid(&mut self, slot: u64, incarnation: u64) -> Result<u32> {
        ensure!(incarnation != 0, "live incarnation must be nonzero");
        let key = (slot, incarnation);
        if let Some(guid) = self.incarnations.get(&key) {
            return Ok(*guid);
        }
        let guid = self.assign_dynamic()?;
        self.incarnations.insert(key, guid);
        Ok(guid)
    }

    /// Forget only retired incarnation mappings. Numeric GUIDs remain consumed
    /// for the lifetime of this driver, including when a pair is requested again.
    pub(crate) fn retain_incarnations(&mut self, retained: &BTreeSet<(u64, u64)>) {
        self.incarnations.retain(|key, _| retained.contains(key));
    }

    /// Aggregate retained bridge identities; this exposes no private mapping.
    pub fn incarnation_count(&self) -> usize {
        self.incarnations.len()
    }

    /// Forget every keyed identity of the actor `key`: the actor, its named
    /// components and its runtime subobjects. Numeric GUIDs stay consumed, so
    /// a later request for `key` gets a fresh GUID, never a forgotten one.
    /// Call only once no live connection can reference `key` again. Returns
    /// the number of identities forgotten.
    pub(crate) fn forget_actor(&mut self, key: ActorKey) -> usize {
        let forgotten: Vec<_> = self
            .keyed
            .range((key, KeyedPart::Actor)..=(key, KeyedPart::Subobject(u32::MAX)))
            .map(|(entry, _)| entry.clone())
            .collect();
        for entry in &forgotten {
            self.keyed.remove(entry);
        }
        forgotten.len()
    }

    /// Forget runtime subobject `index` of the keyed actor `key`, under the
    /// same rule as [`forget_actor`](Self::forget_actor).
    pub(crate) fn forget_subobject(&mut self, key: ActorKey, index: u32) -> bool {
        self.keyed
            .remove(&(key, KeyedPart::Subobject(index)))
            .is_some()
    }

    /// Aggregate retained keyed identities (actors, their named components
    /// and runtime subobjects); this exposes no private mapping.
    pub fn keyed_count(&self) -> usize {
        self.keyed.len()
    }

    /// Aggregate retained static path identities.
    pub fn static_count(&self) -> usize {
        self.statics.len()
    }

    /// Dynamic GUIDs consumed so far: a counter, not retained state. Numeric
    /// GUIDs are never reused; [`assign_dynamic`](Self::assign_dynamic)
    /// refuses once `u32::MAX >> 1` are consumed.
    pub fn dynamic_guids_assigned(&self) -> u32 {
        self.dynamic_index
    }

    /// A component of the keyed world actor `key` (actor GUID `actor`): its
    /// driver-wide GUID, assigned on first use, exported with its name under
    /// the actor the first time `exports`' connection sees it and referenced
    /// plainly afterwards (F-794).
    pub fn export_keyed_subobject(
        &mut self,
        exports: &mut ConnectionExports,
        key: ActorKey,
        actor: u32,
        component: &ComponentExport,
    ) -> Result<NetGuidRef> {
        let guid = self.keyed_guid(key, KeyedPart::Component(component.name.clone()))?;
        if !exports.should_send_full_path(guid) {
            return Ok(NetGuidRef::plain(guid));
        }
        let reference = subobject_export(guid, actor, component)?;
        exports.bunch.insert(guid);
        Ok(reference)
    }

    /// The static GUID of the leaf of `chain` (leaf first), assigning
    /// unassigned segments leaf-first (odd, from 3). For configuration and
    /// tests: it never wraps, and returns the null GUID `0` (assigning
    /// nothing) once the static space is exhausted; composition paths use
    /// [`export_static`](Self::export_static), which refuses instead.
    pub fn assign_static(&mut self, chain: &[PathSegment]) -> u32 {
        self.try_assign_static(chain, false).unwrap_or(0)
    }

    /// [`assign_static`](Self::assign_static) with exhaustion refused, as
    /// [`assign_dynamic`](Self::assign_dynamic) refuses: at most
    /// `u32::MAX >> 1` static GUIDs, checked for every new suffix before any
    /// is assigned, so a refusal leaves the cache unchanged. With `owned`,
    /// keys it creates are tagged as the caller's own and existing tags are
    /// kept; without, every key it touches loses its tag (another user now
    /// references it).
    fn try_assign_static(&mut self, chain: &[PathSegment], owned: bool) -> Result<u32> {
        let keys: Vec<Vec<String>> = (0..chain.len())
            .map(|depth| Self::static_key(&chain[depth..]))
            .collect();
        let new = keys
            .iter()
            .filter(|key| !self.statics.contains_key(*key))
            .count();
        ensure!(
            u32::try_from(new)
                .ok()
                .and_then(|new| self.static_index.checked_add(new))
                .is_some_and(|index| index <= u32::MAX >> 1),
            "static NetGUID space exhausted"
        );
        let mut leaf = 0;
        for (depth, key) in keys.into_iter().enumerate() {
            let guid = match self.statics.get(&key) {
                Some(guid) => {
                    if !owned {
                        self.owned_statics.remove(&key);
                    }
                    *guid
                }
                None => {
                    self.static_index += 1;
                    let guid = (self.static_index << 1) | 1;
                    if owned {
                        self.owned_statics.insert(key.clone());
                    }
                    *self.folded_statics.entry(Self::fold(&key)).or_default() += 1;
                    self.statics.insert(key, guid);
                    guid
                }
            };
            if depth == 0 {
                leaf = guid;
            }
        }
        Ok(leaf)
    }

    /// Whether any static key equals `chain` ignoring ASCII case, as the
    /// engine compares names: one probe of the case-folded index.
    pub(crate) fn has_static_ignoring_case(&self, chain: &[PathSegment]) -> bool {
        #[cfg(test)]
        self.folded_probes
            .0
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.folded_statics
            .contains_key(&Self::fold(&Self::static_key(chain)))
    }

    fn fold(key: &[String]) -> Vec<String> {
        key.iter().map(|path| path.to_ascii_lowercase()).collect()
    }

    /// Static-key probes case-insensitive lookups have made.
    #[cfg(test)]
    pub(crate) fn folded_probes(&self) -> u64 {
        self.folded_probes
            .0
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Whether the case-folded index matches `statics` exactly.
    #[cfg(test)]
    pub(crate) fn folded_index_consistent(&self) -> bool {
        let mut expected: BTreeMap<Vec<String>, usize> = BTreeMap::new();
        for key in self.statics.keys() {
            *expected.entry(Self::fold(key)).or_default() += 1;
        }
        expected == self.folded_statics
    }

    /// Forget the static GUID of exactly `chain`'s leaf under these outers
    /// (not the outers'), only if an owner-tagged export created it and
    /// nothing else has touched it since. The number stays consumed: a
    /// later request assigns a fresh one. The owner calls this only once no
    /// live connection of its own references it.
    pub(crate) fn forget_owned_static(&mut self, chain: &[PathSegment]) -> bool {
        let key = Self::static_key(chain);
        if !self.owned_statics.remove(&key) || self.statics.remove(&key).is_none() {
            return false;
        }
        let folded = Self::fold(&key);
        if let Some(count) = self.folded_statics.get_mut(&folded) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                self.folded_statics.remove(&folded);
            }
        }
        true
    }

    /// The static GUID of exactly `chain`, if assigned.
    #[cfg(test)]
    pub(crate) fn static_guid(&self, chain: &[PathSegment]) -> Option<u32> {
        self.statics.get(&Self::static_key(chain)).copied()
    }

    /// Advance the static counter, to reach the exhaustion boundary in tests.
    #[cfg(test)]
    pub(crate) fn set_static_index(&mut self, index: u32) {
        self.static_index = index;
    }

    fn static_key(chain: &[PathSegment]) -> Vec<String> {
        chain.iter().map(|segment| segment.path.clone()).collect()
    }

    /// The reference for a static chain: a full export (outers by the same
    /// rule) while `exports` says the full path should be sent, a plain
    /// reference otherwise (F-796). Refuses, unchanged, once the static
    /// GUID space is exhausted.
    pub fn export_static(
        &mut self,
        exports: &mut ConnectionExports,
        chain: &[PathSegment],
    ) -> Result<NetGuidRef> {
        self.export_static_tagged(exports, chain, false)
    }

    /// [`export_static`](Self::export_static) for an owner that may later
    /// forget what it created ([`forget_owned_static`](Self::forget_owned_static)):
    /// new keys are tagged as its own; existing keys keep their tag state.
    pub(crate) fn export_static_owned(
        &mut self,
        exports: &mut ConnectionExports,
        chain: &[PathSegment],
    ) -> Result<NetGuidRef> {
        self.export_static_tagged(exports, chain, true)
    }

    fn export_static_tagged(
        &mut self,
        exports: &mut ConnectionExports,
        chain: &[PathSegment],
        owned: bool,
    ) -> Result<NetGuidRef> {
        let guid = self.try_assign_static(chain, owned)?;
        if !exports.should_send_full_path(guid) {
            return Ok(NetGuidRef::plain(guid));
        }
        exports.bunch.insert(guid);
        let segment = chain.first().context("empty static chain")?;
        let outer = if chain.len() > 1 {
            let outer = self.export_static_tagged(exports, &chain[1..], owned)?;
            if outer.export.is_some() {
                outer
            } else {
                // An outer the client already holds is written with only
                // the bare checksum flag, as the original does (F-692,
                // F-859).
                NetGuidRef {
                    guid: outer.guid,
                    export: Some(GuidExport {
                        no_load: chain[1].no_load,
                        path: None,
                        checksum: None,
                        bare_checksum_flag: true,
                    }),
                }
            }
        } else {
            NetGuidRef::null()
        };
        Ok(NetGuidRef {
            guid,
            export: Some(GuidExport {
                no_load: segment.no_load,
                path: Some(ExportPath {
                    outer: Box::new(outer),
                    path: ArchiveText::text(&segment.path)?,
                }),
                checksum: Some(segment.checksum),
                bare_checksum_flag: false,
            }),
        })
    }

    /// A component (subobject) export under a dynamic actor GUID.
    pub fn export_subobject(
        &mut self,
        exports: &mut ConnectionExports,
        actor: u32,
        component: &ComponentExport,
    ) -> Result<(u32, NetGuidRef)> {
        let guid = self.assign_dynamic()?;
        exports.bunch.insert(guid);
        Ok((guid, subobject_export(guid, actor, component)?))
    }

    /// Register the level chain at world start, as the original does before
    /// any player joins.
    pub fn register_level(&mut self, level: &[PathSegment]) -> u32 {
        self.assign_static(level)
    }

    /// Compose the export references of the PlayerController open in the
    /// original's serialization order: actor, archetype, level, the player
    /// state (dynamic, not exported), then the components.
    pub fn player_controller_exports(
        &mut self,
        exports: &mut ConnectionExports,
        profile: &PlayerControllerProfile,
    ) -> Result<(PlayerControllerGuids, Vec<NetGuidRef>)> {
        let actor = self.assign_dynamic()?;
        let archetype_ref = self.export_static(exports, &profile.archetype)?;
        let level_ref = self.export_static(exports, &profile.level)?;
        let player_state = self.assign_dynamic()?;
        let mut references = vec![archetype_ref.clone(), level_ref.clone()];
        let mut components = Vec::with_capacity(profile.components.len());
        for component in &profile.components {
            let (guid, reference) = self.export_subobject(exports, actor, component)?;
            components.push(guid);
            references.push(reference);
        }
        Ok((
            PlayerControllerGuids {
                actor,
                archetype: archetype_ref.guid,
                level: level_ref.guid,
                player_state,
                components,
            },
            references,
        ))
    }
}

/// The export of component `guid` under the dynamic actor `actor`: its name,
/// `no_load` and class checksum, with the actor as a pathless outer carrying
/// `no_load` and the bare checksum flag (F-692, F-778).
fn subobject_export(guid: u32, actor: u32, component: &ComponentExport) -> Result<NetGuidRef> {
    let outer = NetGuidRef {
        guid: actor,
        export: Some(GuidExport {
            no_load: true,
            path: None,
            checksum: None,
            bare_checksum_flag: true,
        }),
    };
    Ok(NetGuidRef {
        guid,
        export: Some(GuidExport {
            no_load: true,
            path: Some(ExportPath {
                outer: Box::new(outer),
                path: ArchiveText::text(&component.name)?,
            }),
            checksum: Some(component.checksum),
            bare_checksum_flag: false,
        }),
    })
}

/// Encode an export-only prefix (`ExportNetGUIDHeader` + `ExportNetGUID`).
pub fn encode_exports(references: &[NetGuidRef], codec: &ActorChannelCodec) -> Result<Payload> {
    let mut writer = BitWriter::new();
    write_export_prefix(&mut writer, references, codec)?;
    Ok(Payload::from_writer(writer))
}

/// The export-only payload of the references that carry an export, in
/// order, or `None` when the connection already has every path.
pub(super) fn exports_of(
    references: &[NetGuidRef],
    codec: &ActorChannelCodec,
) -> Result<Option<Payload>> {
    let exported: Vec<NetGuidRef> = references
        .iter()
        .filter(|reference| reference.export.is_some())
        .cloned()
        .collect();
    if exported.is_empty() {
        return Ok(None);
    }
    encode_exports(&exported, codec).map(Some)
}

/// `WritePackedVector<10, 24>`: each component rounded at a scale of 10; the
/// bit count is `CeilLogTwo(1 + max |v|) - 1` (capped at 24), biased by
/// `1 << (bits + 1)` (F-571, F-573).
pub fn quantize_spawn_vector(value: [f32; 3]) -> anyhow::Result<SpawnVector> {
    anyhow::ensure!(
        value.iter().all(|v| v.is_finite()),
        "spawn vector must be finite"
    );
    let scaled = value.map(|v| (v * 10.0 + 0.5).floor() as i64);
    let max = scaled.iter().map(|v| v.unsigned_abs()).max().unwrap_or(0);
    // Bits needed for max |v|, i.e. CeilLogTwo(1 + max); checked before any cast.
    let ceil_log2 = 64 - max.leading_zeros();
    anyhow::ensure!(
        ceil_log2 <= 24,
        "spawn vector exceeds the 24-bit packed range"
    );
    let bits = ceil_log2.max(1) - 1;
    let bias = 1i64 << (bits + 1);
    let components = scaled.map(|v| (v + bias) as u32);
    Ok(SpawnVector::Quantized { bits, components })
}

/// Server-chosen values of a PlayerController open (F-778).
#[derive(Clone, Debug, PartialEq)]
pub struct PlayerControllerOpenState {
    pub spawn_location: [f32; 3],
    pub net_player_index: u8,
    /// `ENetRole` as seen by the owning client (`ROLE_AutonomousProxy` = 2).
    pub remote_role: u8,
    /// `ROLE_Authority` = 3.
    pub role: u8,
}

/// Handles of the PlayerController layout this composer writes (F-778).
const HANDLE_REMOTE_ROLE: u32 = 5;
const HANDLE_ROLE: u32 = 14;
/// `AActor::ReplicatedMovement` (F-703).
const HANDLE_REPLICATED_MOVEMENT: u32 = 6;
const HANDLE_PLAYER_STATE: u32 = 16;
/// `AController::Pawn` (F-703: `AController` handles 16..17).
pub const CONTROLLER_HANDLE_PAWN: u32 = 17;
const HANDLE_SPAWN_LOCATION: u32 = 19;
/// `AIcarusPlayerController::IcarusPlayerCharacter`, the first handle after
/// `APlayerController`'s 18..19 (F-703, F-704): an object reference that
/// only replication sets on a client, and the controller pawn the record's
/// finalisation check compares (F-1074).
pub const CONTROLLER_HANDLE_ICARUS_PLAYER_CHARACTER: u32 = 20;
/// The first `COMPONENT_HANDLES` components (`BackendProxyComponent`,
/// `PlayerDataComponent`, `BestiaryManagerComponent` in 3.0.31) are also
/// referenced by actor properties; later components only get their own
/// export and block (F-778).
const HANDLE_FIRST_COMPONENT: u32 = 22;
pub const COMPONENT_HANDLES: usize = 3;

pub(super) fn entry(handle: u32, value: RepValue) -> RepEntry {
    RepEntry {
        handle,
        checksum: None,
        value,
    }
}

/// Compose the PlayerController open body: spawn record, `NetPlayerIndex`,
/// the actor's initial properties and the component blocks, using `profile`
/// for component block kinds and the caller's rep layouts.
pub fn compose_player_controller_open_body(
    guids: &PlayerControllerGuids,
    profile: &PlayerControllerProfile,
    state: &PlayerControllerOpenState,
    actor_layout: &[RepCommand],
    component_layout: &[RepCommand],
    codec: &RepLayoutCodec,
) -> Result<PlayerControllerOpenBunchBody> {
    anyhow::ensure!(
        guids.components.len() == profile.components.len(),
        "component GUIDs and profile components differ in count"
    );
    anyhow::ensure!(
        profile.components.len() >= COMPONENT_HANDLES,
        "the PlayerController references {COMPONENT_HANDLES} components by property"
    );
    let spawn = SpawnRecord {
        actor: NetGuidRef::plain(guids.actor),
        dynamic: Some(DynamicSpawn {
            archetype: NetGuidRef::plain(guids.archetype),
            level: Some(NetGuidRef::plain(guids.level)),
            location: Some(quantize_spawn_vector(state.spawn_location)?),
            rotation: None,
            scale: None,
            velocity: None,
        }),
    };
    let mut entries = vec![
        entry(HANDLE_REMOTE_ROLE, RepValue::Byte(state.remote_role)),
        entry(HANDLE_ROLE, RepValue::Byte(state.role)),
        entry(
            HANDLE_PLAYER_STATE,
            RepValue::Object(NetGuidRef::plain(guids.player_state)),
        ),
        entry(
            HANDLE_SPAWN_LOCATION,
            RepValue::Vector(state.spawn_location.map(f32::to_bits)),
        ),
    ];
    for (offset, guid) in guids.components[..COMPONENT_HANDLES].iter().enumerate() {
        entries.push(entry(
            HANDLE_FIRST_COMPONENT + offset as u32,
            RepValue::Object(NetGuidRef::plain(*guid)),
        ));
    }
    let actor_stream = PropertyStream {
        entries,
        terminator_checksum: None,
    };
    let mut blocks = vec![ContentBlock {
        has_rep_layout: true,
        target: BlockTarget::Actor,
        payload: encode_rep_properties(&actor_stream, actor_layout, codec)?,
    }];
    for (component, guid) in profile.components.iter().zip(&guids.components) {
        let target = BlockTarget::SubObject {
            object: NetGuidRef::plain(*guid),
            class: SubObjectClass::StablyNamed,
        };
        match &component.block {
            ComponentBlock::None => {}
            ComponentBlock::CreateOnly => blocks.push(ContentBlock {
                has_rep_layout: false,
                target,
                payload: Payload::from_writer(BitWriter::new()),
            }),
            ComponentBlock::RepBools(values) => {
                let stream = PropertyStream {
                    entries: values
                        .iter()
                        .map(|(handle, flag)| entry(*handle, RepValue::Bool(*flag)))
                        .collect(),
                    terminator_checksum: None,
                };
                blocks.push(ContentBlock {
                    has_rep_layout: true,
                    target,
                    payload: encode_rep_properties(&stream, component_layout, codec)?,
                });
            }
        }
    }
    Ok(PlayerControllerOpenBunchBody {
        spawn,
        net_player_index: state.net_player_index,
        blocks,
    })
}

/// `NAME_Actor`, the hard-coded channel name of actor channels (F-778).
pub const ACTOR_CHANNEL_NAME_INDEX: u32 = 102;
/// The capture's PlayerController channel index (F-778): the first after the
/// control (0) and voice (1) channels.
pub const PLAYER_CONTROLLER_CHANNEL_INDEX: u32 = 2;
/// The PlayerState's channel: the next index after the GameState's (a lab
/// choice keeping the capture's order; it opened the pawn, the GameState and
/// the FLOD first and used 6, F-784, F-794).
pub const PLAYER_STATE_CHANNEL_INDEX: u32 = 5;

/// The level chain of a map package (`/Game/Maps/.../Name`, URL options
/// ignored): `PersistentLevel`, the world (the package's short name) and the
/// package, each `no_load` with checksum `0` (F-778).
pub fn map_level_chain(map_url: &str) -> Result<Vec<PathSegment>> {
    let package = map_url.split('?').next().unwrap_or_default();
    let world = package.rsplit('/').next().unwrap_or_default();
    anyhow::ensure!(
        package.starts_with('/') && !world.is_empty() && package.is_ascii(),
        "map URL does not name a map package"
    );
    Ok(vec![
        PathSegment::new("PersistentLevel", 0, true),
        PathSegment::new(world, 0, true),
        PathSegment::new(package, 0, true),
    ])
}

/// Everything a session needs to open a joined player's PlayerController:
/// release identifiers with the map's level chain, the rep layouts and codec
/// parameters, and lab-chosen state.
#[derive(Clone, Debug)]
pub struct PlayerControllerOpenPlan {
    pub profile: PlayerControllerProfile,
    pub actor_layout: Vec<RepCommand>,
    pub component_layout: Vec<RepCommand>,
    pub engine_net_version: u32,
    /// Server-chosen spawn location (no world geometry is consulted).
    pub spawn_location: [f32; 3],
    pub channel_index: u32,
}

/// One composed open: the export-only payload and the open bunch (its
/// reliable sequence still unset), ready for `UChannel::SendBunch` splitting.
#[derive(Clone, Debug)]
pub struct ComposedOpen {
    pub guids: PlayerControllerGuids,
    pub exports: Payload,
    pub bunch: super::packet::Bunch,
}

/// Compose the PlayerController open for one connection (F-778, F-779): GUID
/// assignment in `cache`, per-connection export state in `exports`, then the
/// export prefix and the body in the connection's byte `order`. The spawn
/// record and handle 19 carry the plan's location.
pub fn compose_player_controller_open(
    cache: &mut NetGuidCache,
    exports: &mut ConnectionExports,
    plan: &PlayerControllerOpenPlan,
    net_player_index: u8,
    order: super::archive::ByteOrder,
) -> Result<ComposedOpen> {
    compose_player_controller_open_at(
        cache,
        exports,
        plan,
        plan.spawn_location,
        net_player_index,
        order,
    )
}

/// [`compose_player_controller_open`] with this connection's placement
/// (F-1140): `spawn_location` goes into the spawn record's packed location
/// and handle 19 `SpawnLocation`, as the plan's does; nothing else changes.
pub fn compose_player_controller_open_at(
    cache: &mut NetGuidCache,
    exports: &mut ConnectionExports,
    plan: &PlayerControllerOpenPlan,
    spawn_location: [f32; 3],
    net_player_index: u8,
    order: super::archive::ByteOrder,
) -> Result<ComposedOpen> {
    use super::actor_channel::{ActorChannelLimits, encode_player_controller_open_bunch_body};
    use super::packet::{Bunch, BunchHeader, Name};
    use super::rep_layout::RepLayoutLimits;
    let codec = ActorChannelCodec {
        engine_net_version: plan.engine_net_version,
        exports_enabled: false,
        has_level: true,
        order,
        limits: ActorChannelLimits::default(),
    };
    exports.begin_bunch();
    let (guids, references) = cache.player_controller_exports(exports, &plan.profile)?;
    let export_payload = encode_exports(&references, &codec)?;
    let state = PlayerControllerOpenState {
        spawn_location,
        net_player_index,
        remote_role: 2,
        role: 3,
    };
    let rep_codec = RepLayoutCodec {
        actor: codec,
        checksums: false,
        limits: RepLayoutLimits::default(),
    };
    let body = compose_player_controller_open_body(
        &guids,
        &plan.profile,
        &state,
        &plan.actor_layout,
        &plan.component_layout,
        &rep_codec,
    )?;
    let payload = encode_player_controller_open_bunch_body(&body, &codec)?;
    let bunch = Bunch {
        header: BunchHeader {
            control: true,
            open: true,
            close: false,
            close_reason: None,
            paused: false,
            reliable: true,
            channel_index: plan.channel_index,
            has_package_map_exports: false,
            has_must_be_mapped_guids: false,
            partial: false,
            reliable_sequence_raw: None,
            partial_initial: false,
            partial_final: false,
            channel_name: Some(Name::Hardcoded(ACTOR_CHANNEL_NAME_INDEX)),
        },
        payload,
    };
    Ok(ComposedOpen {
        guids,
        exports: export_payload,
        bunch,
    })
}

/// The controller possession properties: one actor property update (an actor
/// block, no spawn, no exports) on an open PlayerController channel carrying
/// handle 17 `Pawn` and handle 20 `IcarusPlayerCharacter`, both plain
/// references to `pawn`, encoded against the controller open's own
/// `actor_layout`. The record's finalisation check reads handle 20 (F-1074).
///
/// The original also sends `AttachmentReplication` (AActor handles 7, 9 and
/// 12 of 7..12) to the pawn in the same update; the check does not read them,
/// so they are deferred. Unqualified with a stock client.
pub fn compose_controller_possession_update(
    pawn: u32,
    actor_layout: &[RepCommand],
    codec: &RepLayoutCodec,
) -> Result<Payload> {
    use super::actor_channel::{ActorBunchBody, encode_actor_bunch_body};
    let reference = RepValue::Object(NetGuidRef::plain(pawn));
    let stream = PropertyStream {
        entries: vec![
            entry(CONTROLLER_HANDLE_PAWN, reference.clone()),
            entry(CONTROLLER_HANDLE_ICARUS_PLAYER_CHARACTER, reference),
        ],
        terminator_checksum: None,
    };
    encode_actor_bunch_body(
        &ActorBunchBody {
            spawn: None,
            blocks: vec![ContentBlock {
                has_rep_layout: true,
                target: BlockTarget::Actor,
                payload: encode_rep_properties(&stream, actor_layout, codec)?,
            }],
        },
        &codec.actor,
    )
}

/// The completed-state flattened property handle, distinct from RPC/cache
/// indices. Static provenance inherits F-846/F-1120's layout expansion and
/// current metadata equality; it is not a newly observed live layout.
pub const CONTROLLER_HANDLE_LEFT_PROSPECT_SESSION: u32 = 26;

/// Compose only the qualified completed-state property update. The caller owns
/// all authority, durability and success decisions. This function sends nothing
/// and synthesizes no completion RPC, callback, save receipt or session teardown.
pub fn compose_controller_leave_completed_update(
    plan: &super::release::ControllerLeavePlan,
    value: super::rep_rpc::LeaveProspectSessionType,
    codec: &RepLayoutCodec,
) -> Result<Payload> {
    use super::actor_channel::{ActorBunchBody, encode_actor_bunch_body};
    plan.validate_codec(codec)?;
    let stream = PropertyStream {
        entries: vec![entry(
            CONTROLLER_HANDLE_LEFT_PROSPECT_SESSION,
            RepValue::Enum(u32::from(value as u8)),
        )],
        terminator_checksum: None,
    };
    encode_actor_bunch_body(
        &ActorBunchBody {
            spawn: None,
            blocks: vec![ContentBlock {
                has_rep_layout: true,
                target: BlockTarget::Actor,
                payload: encode_rep_properties(&stream, plan.actor_layout(), codec)?,
            }],
        },
        &codec.actor,
    )
}

/// The PlayerState actor block's handles in the original's first open (F-784):
/// `RemoteRole`, `Owner`, `Role`, `PlayerId`, `UniqueId`, `PlayerNamePrivate`
/// and `AIcarusPlayerState::bIsHost`.
const PS_HANDLE_REMOTE_ROLE: u32 = 5;
const PS_HANDLE_OWNER: u32 = 13;
const PS_HANDLE_ROLE: u32 = 14;
const PS_HANDLE_PLAYER_ID: u32 = 17;
const PS_HANDLE_UNIQUE_ID: u32 = 25;
const PS_HANDLE_PLAYER_NAME: u32 = 26;
const PS_HANDLE_IS_HOST: u32 = 79;
/// `ROLE_SimulatedProxy` and `ROLE_Authority`, as captured (F-784).
const PS_REMOTE_ROLE: u8 = 1;
const PS_ROLE: u8 = 3;

/// Everything a session needs to open a joined player's PlayerState.
#[derive(Clone, Debug)]
pub struct PlayerStateOpenPlan {
    /// `Default__<Class>_C`, then its package.
    pub archetype: Vec<PathSegment>,
    /// `PersistentLevel`, the world, then the map package.
    pub level: Vec<PathSegment>,
    pub layout: Vec<RepCommand>,
    pub engine_net_version: u32,
    pub channel_index: u32,
}

/// Server-side PlayerState values for one player (F-784).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlayerStateOpenState {
    /// The PlayerState's dynamic GUID (assigned with the PlayerController).
    pub player_state: u32,
    /// The owning PlayerController's dynamic GUID.
    pub owner: u32,
    pub player_id: i32,
    pub unique_id: super::control_messages::UniqueNetId,
    pub player_name: ArchiveText,
    pub is_host: bool,
}

/// One composed actor open: the export-only payload (absent when every path
/// when no reference needs its full path on the connection, F-796) and the
/// open bunch.
#[derive(Clone, Debug)]
pub struct ComposedActorOpen {
    pub exports: Option<Payload>,
    pub bunch: super::packet::Bunch,
}

/// The type a server replicates a login's unique net id under
/// (`FUniqueNetIdRepl::NetSerialize`): a named type that has a replication
/// index is written by index (`NULL` -> 1 in the capture, F-636, F-784);
/// every other form is kept.
pub fn replicated_unique_net_id(
    login: &super::control_messages::UniqueNetId,
    indexed: &[(u8, &str)],
) -> super::control_messages::UniqueNetId {
    use super::control_messages::NetIdType;
    let kind = match &login.kind {
        NetIdType::Named(name) => {
            let text = String::from_utf16_lossy(name.units());
            indexed
                .iter()
                .find(|(_, known)| known.eq_ignore_ascii_case(&text))
                .map_or_else(
                    || login.kind.clone(),
                    |(index, _)| NetIdType::Indexed(*index),
                )
        }
        other => other.clone(),
    };
    super::control_messages::UniqueNetId {
        kind,
        value: login.value.clone(),
    }
}

/// Compose the PlayerState open for one connection (F-784): static exports
/// not yet sent to this connection, a dynamic spawn without location, and one
/// actor block with the captured handles.
pub fn compose_player_state_open(
    cache: &mut NetGuidCache,
    exports: &mut ConnectionExports,
    plan: &PlayerStateOpenPlan,
    state: &PlayerStateOpenState,
    order: super::archive::ByteOrder,
) -> Result<ComposedActorOpen> {
    let owner = Some(state.owner);
    let published = BTreeMap::new();
    let channel = plan.channel_index;
    compose_player_state_open_for(
        cache, exports, plan, state, owner, published, channel, order,
    )
}

/// [`compose_player_state_open`] for another player's connection, on
/// `channel_index`: without the Owner reference, whose PlayerController is
/// never open there, and with `published`, the values its owner's connection
/// has received since (none of them has an audience condition, F-1557).
/// `state.owner` is ignored.
pub fn compose_remote_player_state_open(
    cache: &mut NetGuidCache,
    exports: &mut ConnectionExports,
    plan: &PlayerStateOpenPlan,
    state: &PlayerStateOpenState,
    published: BTreeMap<u32, RepValue>,
    channel_index: u32,
    order: super::archive::ByteOrder,
) -> Result<ComposedActorOpen> {
    compose_player_state_open_for(
        cache,
        exports,
        plan,
        state,
        None,
        published,
        channel_index,
        order,
    )
}

#[allow(clippy::too_many_arguments)]
fn compose_player_state_open_for(
    cache: &mut NetGuidCache,
    exports: &mut ConnectionExports,
    plan: &PlayerStateOpenPlan,
    state: &PlayerStateOpenState,
    owner: Option<u32>,
    published: BTreeMap<u32, RepValue>,
    channel_index: u32,
    order: super::archive::ByteOrder,
) -> Result<ComposedActorOpen> {
    use super::rep_layout::RepLayoutLimits;
    let mut values = BTreeMap::from([
        (PS_HANDLE_REMOTE_ROLE, RepValue::Byte(PS_REMOTE_ROLE)),
        (PS_HANDLE_ROLE, RepValue::Byte(PS_ROLE)),
        (PS_HANDLE_PLAYER_ID, RepValue::Int(state.player_id)),
        (
            PS_HANDLE_UNIQUE_ID,
            RepValue::UniqueNetId(state.unique_id.clone()),
        ),
        (
            PS_HANDLE_PLAYER_NAME,
            RepValue::Str(state.player_name.clone()),
        ),
        (PS_HANDLE_IS_HOST, RepValue::Bool(state.is_host)),
    ]);
    if let Some(owner) = owner {
        values.insert(PS_HANDLE_OWNER, RepValue::Object(NetGuidRef::plain(owner)));
    }
    for (handle, value) in published {
        ensure!(
            values.insert(handle, value).is_none(),
            "PlayerState handle {handle} is written by the open itself"
        );
    }
    let stream = PropertyStream {
        entries: values
            .into_iter()
            .map(|(handle, value)| entry(handle, value))
            .collect(),
        terminator_checksum: None,
    };
    let rep_codec = RepLayoutCodec {
        actor: actor_codec(plan.engine_net_version, order),
        checksums: false,
        limits: RepLayoutLimits::default(),
    };
    let spec = ActorOpenSpec {
        actor: state.player_state,
        archetype: plan.archetype.clone(),
        level: plan.level.clone(),
        location: None,
        rotation: None,
        velocity: None,
        blocks: vec![ContentBlock {
            has_rep_layout: true,
            target: BlockTarget::Actor,
            payload: encode_rep_properties(&stream, &plan.layout, &rep_codec)?,
        }],
    };
    compose_actor_open(
        cache,
        exports,
        &spec,
        channel_index,
        plan.engine_net_version,
        order,
    )
}

/// The actor-channel codec the opens use: exports outside the body, levels
/// present, the connection's byte order.
pub(super) fn actor_codec(
    engine_net_version: u32,
    order: super::archive::ByteOrder,
) -> ActorChannelCodec {
    ActorChannelCodec {
        engine_net_version,
        exports_enabled: false,
        has_level: true,
        order,
        limits: super::actor_channel::ActorChannelLimits::default(),
    }
}

/// A dynamic actor to open on a channel: its GUID, archetype and level chains,
/// optional spawn transform/motion, and its initial content blocks.
#[derive(Clone, Debug)]
pub struct ActorOpenSpec {
    /// The actor's dynamic GUID. [`super::peer_lab::PeerLab::open_actor`]
    /// ignores the caller's value and assigns its driver-wide GUID.
    pub actor: u32,
    /// `Default__<Class>_C`, then its package.
    pub archetype: Vec<PathSegment>,
    /// `PersistentLevel`, the world, then the map package.
    pub level: Vec<PathSegment>,
    pub location: Option<[f32; 3]>,
    /// Authored pitch, yaw and roll in degrees (16-bit spawn rotator).
    pub rotation: Option<[f32; 3]>,
    /// Authored linear velocity (spawn packed vector `<10,24>`).
    pub velocity: Option<[f32; 3]>,
    pub blocks: Vec<ContentBlock>,
}

/// Compose a dynamic actor's open for one connection, as the original's
/// PlayerState open is framed (F-784): exports for the static paths the
/// connection has not received, the spawn record (location quantized like
/// the PlayerController's, F-779) and the content blocks.
pub fn compose_actor_open(
    cache: &mut NetGuidCache,
    exports: &mut ConnectionExports,
    spec: &ActorOpenSpec,
    channel_index: u32,
    engine_net_version: u32,
    order: super::archive::ByteOrder,
) -> Result<ComposedActorOpen> {
    let codec = actor_codec(engine_net_version, order);
    // Validate spawn precision independently of any property-6 block, before
    // touching GUID/export state. These are not the AActor movement defaults.
    let location = spec.location.map(quantize_spawn_vector).transpose()?;
    let rotation = spec
        .rotation
        .map(|[pitch, yaw, roll]| {
            super::actor_channel::CompressedRotator::from_degrees(pitch, yaw, roll)
        })
        .transpose()?;
    let velocity = spec.velocity.map(quantize_spawn_vector).transpose()?;
    exports.begin_bunch();
    let archetype = cache.export_static(exports, &spec.archetype)?;
    let level = cache.export_static(exports, &spec.level)?;
    let export_payload = exports_of(&[archetype.clone(), level.clone()], &codec)?;
    let spawn = SpawnRecord {
        actor: NetGuidRef::plain(spec.actor),
        dynamic: Some(DynamicSpawn {
            archetype: NetGuidRef::plain(archetype.guid),
            level: Some(NetGuidRef::plain(level.guid)),
            location,
            rotation,
            scale: None,
            velocity,
        }),
    };
    let bunch = actor_open_bunch(spawn, spec.blocks.clone(), channel_index, &codec)?;
    Ok(ComposedActorOpen {
        exports: export_payload,
        bunch,
    })
}

/// The open bunch of a dynamic actor: control, open and reliable on
/// `channel_index` under `NAME_Actor`, its reliable sequence still unset,
/// carrying `spawn` and `blocks` (F-778, F-784).
pub(super) fn actor_open_bunch(
    spawn: SpawnRecord,
    blocks: Vec<ContentBlock>,
    channel_index: u32,
    codec: &ActorChannelCodec,
) -> Result<super::packet::Bunch> {
    use super::actor_channel::{ActorBunchBody, encode_actor_bunch_body};
    use super::packet::{Bunch, BunchHeader, Name};
    let body = ActorBunchBody {
        spawn: Some(spawn),
        blocks,
    };
    Ok(Bunch {
        header: BunchHeader {
            control: true,
            open: true,
            close: false,
            close_reason: None,
            paused: false,
            reliable: true,
            channel_index,
            has_package_map_exports: false,
            has_must_be_mapped_guids: false,
            partial: false,
            reliable_sequence_raw: None,
            partial_initial: false,
            partial_final: false,
            channel_name: Some(Name::Hardcoded(ACTOR_CHANNEL_NAME_INDEX)),
        },
        payload: encode_actor_bunch_body(&body, codec)?,
    })
}

/// `ROLE_SimulatedProxy` and `ROLE_Authority`: the roles 286 of the capture's
/// 287 actor opens carry (F-791). Independent of the PlayerState constants,
/// which match them by capture (F-784).
const WORLD_REMOTE_ROLE: u8 = 1;
const WORLD_ROLE: u8 = 3;

/// The initial actor block of a world actor's open: `RemoteRole =
/// ROLE_SimulatedProxy` (handle 5) and `Role = ROLE_Authority` (handle 14),
/// as 286 of the capture's 287 actor opens carry (the other is the joining
/// player's own pawn, `RemoteRole = 2`; F-791). Encoded against the `AActor`
/// handle prefix, which every class layout shares (F-703); handles are packed.
/// Both values are single bytes, so the block is the same in either byte
/// order and one encoding serves every connection.
pub fn actor_role_block(engine_net_version: u32) -> Result<ContentBlock> {
    world_actor_block(engine_net_version, None)
}

/// `AActor::ReplicatedMovement` (handle 6) of a resting actor at `location`:
/// no flags, zero rotation (every byte-rotator axis absent) and zero linear
/// velocity, quantized at the `AActor` defaults the opens are encoded with
/// (whole-number location and velocity, byte rotation; F-588, F-589).
pub fn resting_movement(location: [f32; 3]) -> Result<super::rep_layout::RepMovement> {
    authored_movement(location, [0.0; 3], [0.0; 3])
}

/// Authored motion at the AActor defaults (F-588, F-589), with no physics
/// flags or angular velocity. All fields use canonical quantization, including
/// absent zero rotator axes, so equality is equality of transmitted values.
pub fn authored_movement(
    location: [f32; 3],
    rotation: [f32; 3],
    velocity: [f32; 3],
) -> Result<super::rep_layout::RepMovement> {
    use super::rep_layout::{ByteRotator, MovementRotation, RepMovement, quantize_vector};
    Ok(RepMovement {
        flags: 0,
        location: quantize_vector(location, super::rep_layout::MovementLevel::Whole.packing())?,
        rotation: Some(MovementRotation::Bytes(ByteRotator::from_degrees(
            rotation[0],
            rotation[1],
            rotation[2],
        )?)),
        linear_velocity: quantize_vector(
            velocity,
            super::rep_layout::MovementLevel::Whole.packing(),
        )?,
        angular_velocity: None,
    })
}

/// Recover only actual handles 1, 4 and 6 in transmission order. Neither spawn
/// fields nor absent properties establish a class default. An opaque actor
/// property block invalidates all earlier knowledge; later known fields
/// reestablish only themselves. The separate managed bit remembers explicit
/// flags even when their values subsequently become unknown.
pub(super) fn initial_actor_properties(
    blocks: &[ContentBlock],
    engine_net_version: u32,
    order: super::archive::ByteOrder,
) -> (std::collections::BTreeMap<u32, RepValue>, bool) {
    use super::rep_layout::{
        MovementLevel, RepLayoutLimits, RotationLevel, actor_rep_layout, parse_rep_properties,
    };
    let layout = actor_rep_layout(
        MovementLevel::Whole,
        MovementLevel::Whole,
        RotationLevel::Bytes,
    );
    let codec = RepLayoutCodec {
        actor: actor_codec(engine_net_version, order),
        checksums: false,
        limits: RepLayoutLimits::default(),
    };
    let mut values = std::collections::BTreeMap::new();
    let mut flags_managed = false;
    for block in blocks
        .iter()
        .filter(|block| block.target == BlockTarget::Actor)
    {
        if !block.has_rep_layout {
            values.clear();
            continue;
        }
        let Ok(stream) = parse_rep_properties(&block.payload, &layout, &codec) else {
            values.clear();
            continue;
        };
        for entry in stream.entries {
            if matches!(entry.handle, 1 | 4 | HANDLE_REPLICATED_MOVEMENT) {
                flags_managed |= matches!(entry.handle, 1 | 4);
                values.insert(entry.handle, entry.value);
            }
        }
    }
    (values, flags_managed)
}

/// An actor block on the `AActor` handle prefix (F-703): the world-actor
/// roles (F-791) when `roles`, and `ReplicatedMovement` (handle 6) when given.
/// Every value is bit-serialized, so the encoding does not depend on the
/// connection's byte order.
fn actor_handles_block(
    engine_net_version: u32,
    roles: bool,
    movement: Option<super::rep_layout::RepMovement>,
    hidden: Option<bool>,
    can_be_damaged: Option<bool>,
) -> Result<ContentBlock> {
    use super::rep_layout::{MovementLevel, RepLayoutLimits, RotationLevel, actor_rep_layout};
    let mut entries = Vec::new();
    if let Some(hidden) = hidden {
        entries.push(entry(1, RepValue::Bool(hidden)));
    }
    if let Some(can_be_damaged) = can_be_damaged {
        entries.push(entry(4, RepValue::Bool(can_be_damaged)));
    }
    if roles {
        entries.push(entry(HANDLE_REMOTE_ROLE, RepValue::Byte(WORLD_REMOTE_ROLE)));
    }
    if let Some(movement) = movement {
        entries.push(entry(
            HANDLE_REPLICATED_MOVEMENT,
            RepValue::Movement(movement),
        ));
    }
    if roles {
        entries.push(entry(HANDLE_ROLE, RepValue::Byte(WORLD_ROLE)));
    }
    let codec = RepLayoutCodec {
        actor: actor_codec(engine_net_version, super::archive::ByteOrder::Little),
        checksums: false,
        limits: RepLayoutLimits::default(),
    };
    let layout = actor_rep_layout(
        MovementLevel::Whole,
        MovementLevel::Whole,
        RotationLevel::Bytes,
    );
    let stream = PropertyStream {
        entries,
        terminator_checksum: None,
    };
    Ok(ContentBlock {
        has_rep_layout: true,
        target: BlockTarget::Actor,
        payload: encode_rep_properties(&stream, &layout, &codec)?,
    })
}

/// A world actor's initial block: the roles (F-791), plus its resting
/// `ReplicatedMovement` when `movement` is given (30 of the capture's 287
/// opens carry handle 6).
pub fn world_actor_block(
    engine_net_version: u32,
    movement: Option<super::rep_layout::RepMovement>,
) -> Result<ContentBlock> {
    world_actor_state_block(engine_net_version, movement, None)
}

/// Authored initial state on the existing supported AActor prefix. Both flags
/// are explicit, including false; no CDO/default or subclass claim follows.
pub fn world_actor_state_block(
    engine_net_version: u32,
    movement: Option<super::rep_layout::RepMovement>,
    flags: Option<crate::replication::NetActorFlags>,
) -> Result<ContentBlock> {
    actor_handles_block(
        engine_net_version,
        true,
        movement,
        flags.map(|flags| flags.hidden),
        flags.map(|flags| flags.can_be_damaged),
    )
}

/// Authored per-field delta. Absent fields are omitted, never inferred false.
/// Complete movement retains the existing canonical AActor quantization.
pub fn actor_properties_update_block(
    engine_net_version: u32,
    movement: Option<super::rep_layout::RepMovement>,
    hidden: Option<bool>,
    can_be_damaged: Option<bool>,
) -> Result<ContentBlock> {
    actor_handles_block(engine_net_version, false, movement, hidden, can_be_damaged)
}

/// A property update carrying only `ReplicatedMovement` (handle 6).
pub fn movement_update_block(
    engine_net_version: u32,
    movement: super::rep_layout::RepMovement,
) -> Result<ContentBlock> {
    actor_properties_update_block(engine_net_version, Some(movement), None, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dynamic_guid_exhaustion_is_atomic_and_cached_identities_remain_available() {
        let mut cache = NetGuidCache::new();
        let key = ActorKey::World(7);
        let actor = cache.actor_guid(key).unwrap();
        let subobject = cache.subobject_guid(key, 0).unwrap();
        let component = cache
            .keyed_guid(key, KeyedPart::Component("root".into()))
            .unwrap();
        let incarnation = cache.incarnation_guid(7, 1).unwrap();
        cache.assign_static(&[PathSegment::new("/Authored/Level", 0, true)]);
        cache.dynamic_index = (u32::MAX >> 1) - 1;
        assert_eq!(cache.assign_dynamic().unwrap(), 0xffff_fffe);
        let exhausted = cache.clone();

        assert!(cache.assign_dynamic().is_err());
        assert!(cache.actor_guid(ActorKey::World(8)).is_err());
        assert!(cache.subobject_guid(key, 1).is_err());
        assert!(
            cache
                .keyed_guid(key, KeyedPart::Component("new".into()))
                .is_err()
        );
        assert!(cache.incarnation_guid(7, 2).is_err());
        assert!(cache.incarnation_guid(7, 0).is_err());
        assert_eq!(cache.dynamic_index, exhausted.dynamic_index);
        assert_eq!(cache.static_index, exhausted.static_index);
        assert_eq!(cache.keyed, exhausted.keyed);
        assert_eq!(cache.statics, exhausted.statics);
        assert_eq!(cache.incarnations, exhausted.incarnations);

        assert_eq!(cache.actor_guid(key).unwrap(), actor);
        assert_eq!(cache.subobject_guid(key, 0).unwrap(), subobject);
        assert_eq!(
            cache
                .keyed_guid(key, KeyedPart::Component("root".into()))
                .unwrap(),
            component
        );
        assert_eq!(cache.incarnation_guid(7, 1).unwrap(), incarnation);
        assert_eq!(cache.dynamic_index, exhausted.dynamic_index);
        cache.retain_incarnations(&BTreeSet::new());
        assert_eq!(cache.incarnation_count(), 0);
        assert!(cache.incarnation_guid(7, 1).is_err());
        assert_eq!(cache.dynamic_index, exhausted.dynamic_index);
        assert_eq!(cache.actor_guid(key).unwrap(), actor);
    }

    #[test]
    fn incarnation_namespace_and_pruning_preserve_other_identities_without_reusing_guids() {
        let mut cache = NetGuidCache::new();
        assert!(cache.incarnation_guid(9, 0).is_err());
        assert_eq!(cache.dynamic_index, 0);
        assert_eq!(cache.incarnation_count(), 0);
        let world = cache.actor_guid(ActorKey::World(9)).unwrap();
        let session = cache.actor_guid(ActorKey::Session(9)).unwrap();
        let subobject = cache.subobject_guid(ActorKey::World(9), 1).unwrap();
        let first = cache.incarnation_guid(9, 1).unwrap();
        let second = cache.incarnation_guid(9, 2).unwrap();
        let other_slot = cache.incarnation_guid(10, 1).unwrap();
        let ids = BTreeSet::from([world, session, subobject, first, second, other_slot]);
        assert_eq!(ids.len(), 6);
        assert!(ids.iter().all(|guid| *guid != 0 && guid & 1 == 0));
        assert_eq!(cache.incarnation_guid(9, 1).unwrap(), first);
        assert_eq!(cache.incarnation_count(), 3);
        let path = [PathSegment::new("/Authored/Archetype", 42, false)];
        let static_guid = cache.assign_static(&path);
        let before_prune = cache.clone();
        cache.retain_incarnations(&BTreeSet::from([(9, 2)]));
        assert_eq!(cache.incarnation_count(), 1);
        assert_eq!(cache.dynamic_index, before_prune.dynamic_index);
        assert_eq!(cache.keyed, before_prune.keyed);
        assert_eq!(cache.statics, before_prune.statics);
        assert_eq!(cache.static_index, before_prune.static_index);
        assert_eq!(cache.incarnation_guid(9, 2).unwrap(), second);
        assert_eq!(cache.actor_guid(ActorKey::World(9)).unwrap(), world);
        assert_eq!(cache.actor_guid(ActorKey::Session(9)).unwrap(), session);
        assert_eq!(
            cache.subobject_guid(ActorKey::World(9), 1).unwrap(),
            subobject
        );
        assert_eq!(cache.assign_static(&path), static_guid);
        let reassigned = cache.incarnation_guid(9, 1).unwrap();
        assert!(!ids.contains(&reassigned));
        assert!(reassigned > other_slot);
        assert_eq!(cache.incarnation_count(), 2);
        assert_eq!(cache.dynamic_index, before_prune.dynamic_index + 1);
    }

    #[test]
    fn forgetting_an_actor_releases_only_its_identities_and_never_reuses_guids() {
        let mut cache = NetGuidCache::new();
        let (gone, kept) = (
            ActorKey::Session(1 << 32 | 7),
            ActorKey::Session(1 << 32 | 8),
        );
        let actor = cache.actor_guid(gone).unwrap();
        let component = cache
            .keyed_guid(gone, KeyedPart::Component("root".into()))
            .unwrap();
        let subobjects = [0, u32::MAX].map(|index| cache.subobject_guid(gone, index).unwrap());
        let kept_actor = cache.actor_guid(kept).unwrap();
        let kept_subobject = cache.subobject_guid(kept, 0).unwrap();
        let world = cache.actor_guid(ActorKey::World(7)).unwrap();
        let path = [PathSegment::new("/Authored/Archetype", 42, false)];
        let static_guid = cache.assign_static(&path);
        let consumed = cache.dynamic_guids_assigned();
        assert_eq!(cache.keyed_count(), 7);

        assert!(cache.forget_subobject(kept, 0));
        assert!(!cache.forget_subobject(kept, 0));
        assert_eq!(cache.forget_actor(gone), 4);
        assert_eq!(cache.forget_actor(gone), 0);
        assert_eq!(cache.keyed_count(), 2);
        assert_eq!(cache.static_count(), 1);
        assert_eq!(cache.dynamic_guids_assigned(), consumed);
        assert_eq!(cache.actor_guid(kept).unwrap(), kept_actor);
        assert_eq!(cache.actor_guid(ActorKey::World(7)).unwrap(), world);
        assert_eq!(cache.assign_static(&path), static_guid);
        // A forgotten identity asked for again is fresh, never a released GUID.
        let again = [
            cache.actor_guid(gone).unwrap(),
            cache.subobject_guid(gone, 0).unwrap(),
            cache.subobject_guid(kept, 0).unwrap(),
        ];
        let released = [
            actor,
            component,
            subobjects[0],
            subobjects[1],
            kept_subobject,
        ];
        assert!(again.iter().all(|guid| *guid > consumed << 1));
        assert!(again.iter().all(|guid| !released.contains(guid)));
    }
}
