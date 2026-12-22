//! An immutable, owned input for import assessment and future semantic adapters.
//! Decoding and lossless typing do not authorize world publication.
use std::{
    collections::HashMap,
    fmt,
    hash::{Hash, Hasher},
    io::Read,
    mem::size_of,
    ops::Range,
    sync::Arc,
};

use anyhow::{Context, Result, ensure};
use serde::Serialize;

use crate::{
    experimental::{
        archive::{ByteOrder, decode_string},
        component::MAX_BOUNDED_COMPONENT_BYTES,
        property_tree::{BaseComponentTree, MAX_TREE_DEPTH, MAX_TREE_NODES, TreeLimits},
        recorders::{
            DroppedPlayerIndices, SavedControllerAssignments, SavedPlayerCharacter,
            SavedPlayerController, StagedPlayerRecorders, StagedProspectSaveState,
            StagedRecorderDecision, StagedRootValues, lookup_recorder_ctor_defaults,
            read_recorders, stage_prospect_save_state_for_import,
        },
        release::ReleasePin,
        restore_rules::{RecorderCtorDefaults, names_match, recorded_level},
        struct_array::MAX_BOUNDED_STRUCT_ARRAY_BYTES,
        tagged::{TagProfile, read_root},
        typed_value::{
            TypedBudgetExceeded, TypedComponent, TypedSummary, TypingBudget, typing_requirement,
        },
    },
    native_players::{PlayerCheckpoint, PlayerContext, PlayerKey, PlayerSnapshot},
    preservation::{PreserveLimits, PreservedSection},
    prospect::{EnvelopeInspection, decode_envelope},
};

pub const MAX_CANDIDATE_OWNED_BYTES: usize = 256 * 1024 * 1024;
pub const MAX_CANDIDATE_TYPED_ELEMENTS: usize = 1 << 20;
const PROFILE: TagProfile = TagProfile::MemoryArchive522;
const TREE_LIMITS: TreeLimits = TreeLimits {
    max_depth: MAX_TREE_DEPTH,
    max_nodes: MAX_TREE_NODES,
    struct_array_bytes: MAX_BOUNDED_STRUCT_ARRAY_BYTES,
    container_struct_bytes: None,
};

/// Retained allocation allowances, not a process RSS or peak-memory guarantee.
/// Envelope, staging and preservation retain their independent input ceilings.
/// The defaults also govern `plan_import`, `planned_actors` and `import-save`.
/// Exhaustion rejects the whole candidate, even when a dropped recorder caused
/// it: resource-policy errors are never downgraded to optional typing outcomes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct CandidateLimits {
    pub owned_bytes: usize,
    pub typed_elements: usize,
}

impl Default for CandidateLimits {
    fn default() -> Self {
        Self {
            owned_bytes: MAX_CANDIDATE_OWNED_BYTES,
            typed_elements: MAX_CANDIDATE_TYPED_ELEMENTS,
        }
    }
}

/// Count-only qualification of a successfully decoded candidate. No source
/// identity, saved values or semantic-import readiness is exposed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CandidateInspection {
    pub validation: &'static str,
    pub payload_bytes: usize,
    pub recorders: CandidateRecorderCounts,
    pub allocation: CandidateAllocationInspection,
    pub world_imported: bool,
    pub gameplay_ready: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct CandidateRecorderCounts {
    pub total: usize,
    pub retained: usize,
    pub dropped: usize,
    /// Includes both retained and dropped recorders.
    pub lossless: usize,
    /// Includes both retained and dropped recorders.
    pub unavailable: usize,
    /// Leaves in losslessly typed recorders only; unavailable typing is not
    /// counted as zero uninterpreted leaves.
    pub retained_uninterpreted_leaves: usize,
    pub dropped_uninterpreted_leaves: usize,
}

/// Conservative retained-allocation charges, not actual heap use, peak memory
/// or process RSS. Temporary decoding allocations have independent bounds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CandidateAllocationInspection {
    pub accounting: &'static str,
    pub charged_owned_bytes: usize,
    pub charged_typed_elements: usize,
    pub configured_limits: CandidateLimits,
    pub default_limits: CandidateLimits,
    pub implementation_limits: CandidateLimits,
    /// Maximum retained charges plus each sequential preflight reservation.
    /// These limits suffice to repeat this decode under the same implementation.
    pub required_decode_limits: CandidateLimits,
    /// Remaining retained allowance, not RAM or a promise that another
    /// component's transient preflight can be admitted.
    pub remaining_headroom: CandidateLimits,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecorderTypingFailure {
    Framing,
    Typing,
    Encoding,
    RoundTripMismatch,
}

pub struct LosslessRecorder {
    component: TypedComponent,
    summary: TypedSummary,
}

pub enum RecorderTyping {
    Lossless(Box<LosslessRecorder>),
    Unavailable(RecorderTypingFailure),
}

impl RecorderTyping {
    pub fn lossless(&self) -> Option<(&TypedComponent, &TypedSummary)> {
        match self {
            Self::Lossless(value) => Some((&value.component, &value.summary)),
            Self::Unavailable(_) => None,
        }
    }
}

pub struct DecodedRecorder {
    source_index: usize,
    record_span: Range<usize>,
    class_value_span: Range<usize>,
    binary_data_span: Range<usize>,
    class_units: Box<[u16]>,
    defaults: Option<RecorderCtorDefaults>,
    decision: StagedRecorderDecision,
    typing: RecorderTyping,
}

impl DecodedRecorder {
    pub fn source_index(&self) -> usize {
        self.source_index
    }
    /// Exact identity, independent of the CRC-based experimental class lookup.
    pub fn class_units(&self) -> &[u16] {
        &self.class_units
    }
    pub fn defaults(&self) -> Option<RecorderCtorDefaults> {
        self.defaults
    }
    pub fn decision(&self) -> &StagedRecorderDecision {
        &self.decision
    }
    pub fn typing(&self) -> &RecorderTyping {
        &self.typing
    }
}

pub(crate) struct ImportRootReferences {
    pub(crate) prospect_dt_key: Vec<u16>,
    pub(crate) prospect_map_name: Vec<u16>,
    pub(crate) faction_mission_dt_key: Vec<u16>,
    pub(crate) setting_row_names: Vec<Vec<u16>>,
}

enum CandidateSource {
    Envelope(EnvelopeInspection),
    Preserved(Arc<PreservedSection>),
}

pub struct DecodedImportCandidate {
    envelope: Option<EnvelopeInspection>,
    payload: Box<[u8]>,
    preserved: Arc<PreservedSection>,
    staged: StagedProspectSaveState,
    root_values: StagedRootValues,
    root_references: ImportRootReferences,
    recorders: Box<[DecodedRecorder]>,
    limits: CandidateLimits,
    required_decode_limits: CandidateLimits,
    owned_bytes: usize,
    typed_elements: usize,
}

fn charge(total: &mut usize, bytes: usize, limit: usize) -> Result<()> {
    *total = total
        .checked_add(bytes)
        .context("import candidate allocation overflow")?;
    ensure!(*total <= limit, "import candidate allocation limit");
    Ok(())
}

fn span(payload: &[u8], bytes: &[u8]) -> Result<Range<usize>> {
    let start = (bytes.as_ptr() as usize)
        .checked_sub(payload.as_ptr() as usize)
        .context("import candidate source span invalid")?;
    let end = start
        .checked_add(bytes.len())
        .context("import candidate source span overflow")?;
    ensure!(
        end <= payload.len(),
        "import candidate source span outside payload"
    );
    Ok(start..end)
}

impl DecodedImportCandidate {
    pub fn decode(reader: impl Read) -> Result<Self> {
        Self::decode_with_limits(reader, CandidateLimits::default())
    }

    pub fn decode_with_limits(reader: impl Read, limits: CandidateLimits) -> Result<Self> {
        Self::check_limits(limits)?;
        let validated = decode_envelope(reader)?;
        Self::from_payload(
            validated.payload,
            CandidateSource::Envelope(validated.inspection),
            limits,
        )
    }

    /// Rebuild the full candidate from a snapshot without the original envelope.
    pub fn from_preserved(source: Arc<PreservedSection>) -> Result<Self> {
        Self::from_preserved_with_limits(source, CandidateLimits::default())
    }

    /// Reverify the supplied section and charge it in full, even when shared.
    /// The original native encoding can differ in size from opaque preservation.
    pub fn from_preserved_with_limits(
        source: Arc<PreservedSection>,
        limits: CandidateLimits,
    ) -> Result<Self> {
        Self::check_limits(limits)?;
        let payload = source.verified_payload()?;
        Self::from_payload(payload, CandidateSource::Preserved(source), limits)
    }

    fn check_limits(limits: CandidateLimits) -> Result<()> {
        ensure!(
            limits.owned_bytes <= MAX_CANDIDATE_OWNED_BYTES
                && limits.typed_elements <= MAX_CANDIDATE_TYPED_ELEMENTS,
            "import candidate limits exceed implementation ceilings"
        );
        Ok(())
    }

    fn from_payload(
        payload: Vec<u8>,
        source: CandidateSource,
        limits: CandidateLimits,
    ) -> Result<Self> {
        let tags = read_root(&payload, PROFILE).context("invalid experimental root tags")?;
        let staged = stage_prospect_save_state_for_import(
            &tags.tags,
            PROFILE,
            MAX_BOUNDED_COMPONENT_BYTES,
            None,
        )
        .context("invalid staged FProspectSaveState")?;
        let framed =
            read_recorders(&tags.tags, PROFILE).context("invalid experimental recorder framing")?;
        ensure!(
            staged.decisions.len() == framed.records().len(),
            "staging decisions do not match the recorder array"
        );

        let (envelope, preserved) = match source {
            // Avoid a second set of recorder trees on initial decode.
            CandidateSource::Envelope(inspection) => {
                let section = PreservedSection::from_inner_payload(
                    &payload,
                    PreserveLimits {
                        component_bytes: 1,
                        ..PreserveLimits::default()
                    },
                )?;
                (Some(inspection), Arc::new(section))
            }
            // Re-encoding opaque components could change the sidecar identity.
            CandidateSource::Preserved(section) => (None, section),
        };
        let references = ImportRootReferences {
            prospect_dt_key: staged.prospect_dt_key,
            prospect_map_name: staged.prospect_map_name,
            faction_mission_dt_key: staged.faction_mission_dt_key,
            setting_row_names: staged.setting_row_names,
        };
        let mut owned = size_of::<Self>();
        let limit = limits.owned_bytes;
        charge(&mut owned, payload.len(), limit)?;
        charge(&mut owned, 2 * size_of::<usize>(), limit)?; // Arc reference counts
        charge(&mut owned, preserved.held_bytes(), limit)?;
        charge(&mut owned, staged.root_values.owned_bytes()?, limit)?;
        for units in [
            &references.prospect_dt_key,
            &references.prospect_map_name,
            &references.faction_mission_dt_key,
        ] {
            charge(
                &mut owned,
                units
                    .capacity()
                    .checked_mul(size_of::<u16>())
                    .context("import candidate allocation overflow")?,
                limit,
            )?;
        }
        charge(
            &mut owned,
            references
                .setting_row_names
                .capacity()
                .checked_mul(size_of::<Vec<u16>>())
                .context("import candidate allocation overflow")?,
            limit,
        )?;
        for units in &references.setting_row_names {
            charge(
                &mut owned,
                units
                    .capacity()
                    .checked_mul(size_of::<u16>())
                    .context("import candidate allocation overflow")?,
                limit,
            )?;
        }
        // Include the possible boxed typed result and summary for every record
        // before allocating the recorder collection. Unavailable outcomes use less.
        charge(
            &mut owned,
            framed
                .records()
                .len()
                .checked_mul(size_of::<DecodedRecorder>() + size_of::<LosslessRecorder>())
                .context("import candidate allocation overflow")?,
            limit,
        )?;
        let mut recorders = Vec::with_capacity(framed.records().len());
        let mut elements = 0usize;
        let mut required = CandidateLimits {
            owned_bytes: owned,
            typed_elements: elements,
        };
        for (index, (recorder, decision)) in
            framed.records().iter().zip(staged.decisions).enumerate()
        {
            let class = decode_string(recorder.class_value, ByteOrder::Little)
                .context("invalid experimental recorder class string")?;
            ensure!(
                class.consumed == recorder.class_value.len(),
                "trailing recorder class bytes"
            );
            charge(
                &mut owned,
                class
                    .units
                    .len()
                    .checked_mul(size_of::<u16>())
                    .context("import candidate allocation overflow")?,
                limit,
            )?;
            let defaults = lookup_recorder_ctor_defaults(&class.units);
            ensure!(
                !decision.retained || defaults.is_some(),
                "retained recorder class has no constructor defaults"
            );
            let mut budget = TypingBudget::new(limit - owned, limits.typed_elements - elements);
            let typing = match BaseComponentTree::parse(
                recorder.binary_data,
                PROFILE,
                MAX_BOUNDED_COMPONENT_BYTES,
                TREE_LIMITS,
            ) {
                Err(_) => RecorderTyping::Unavailable(RecorderTypingFailure::Framing),
                Ok(tree) => {
                    // Count the full requirement on top of prior retained charges.
                    // The local budget checks it, then commits only retained bytes;
                    // this high-water mark also accounts for sequential re-encoding
                    // before the next component. Optional typing/encoding failures
                    // needed admission even though they retain no result.
                    let requirement = typing_requirement(&tree)?;
                    required.owned_bytes = required.owned_bytes.max(
                        owned
                            .checked_add(requirement.bytes)
                            .ok_or(TypedBudgetExceeded)?,
                    );
                    required.typed_elements = required.typed_elements.max(
                        elements
                            .checked_add(requirement.elements)
                            .ok_or(TypedBudgetExceeded)?,
                    );
                    match TypedComponent::from_component_with_budget(&tree, &mut budget) {
                        Err(error) if error.is::<TypedBudgetExceeded>() => return Err(error),
                        Err(_) => RecorderTyping::Unavailable(RecorderTypingFailure::Typing),
                        Ok((component, summary)) => match component.to_bytes() {
                            Err(_) => RecorderTyping::Unavailable(RecorderTypingFailure::Encoding),
                            Ok(bytes) if bytes != recorder.binary_data => {
                                RecorderTyping::Unavailable(
                                    RecorderTypingFailure::RoundTripMismatch,
                                )
                            }
                            Ok(_) => {
                                charge(&mut owned, budget.charged_bytes(), limit)?;
                                charge(
                                    &mut elements,
                                    budget.charged_elements(),
                                    limits.typed_elements,
                                )?;
                                RecorderTyping::Lossless(Box::new(LosslessRecorder {
                                    component,
                                    summary,
                                }))
                            }
                        },
                    }
                }
            };
            recorders.push(DecodedRecorder {
                source_index: index,
                record_span: span(&payload, recorder.record)?,
                class_value_span: span(&payload, recorder.class_value)?,
                binary_data_span: span(&payload, recorder.binary_data)?,
                class_units: class.units.into_boxed_slice(),
                defaults,
                decision,
                typing,
            });
        }
        required.owned_bytes = required.owned_bytes.max(owned);
        required.typed_elements = required.typed_elements.max(elements);
        Ok(Self {
            envelope,
            payload: payload.into_boxed_slice(),
            preserved,
            staged: staged.summary,
            root_values: staged.root_values,
            root_references: references,
            recorders: recorders.into_boxed_slice(),
            limits,
            required_decode_limits: required,
            owned_bytes: owned,
            typed_elements: elements,
        })
    }

    /// Inspect the existing decode without rereading or interpreting its values.
    pub fn inspection(&self) -> CandidateInspection {
        let mut recorders = CandidateRecorderCounts {
            total: self.recorders.len(),
            ..CandidateRecorderCounts::default()
        };
        for recorder in &self.recorders {
            if recorder.decision.retained {
                recorders.retained += 1;
            } else {
                recorders.dropped += 1;
            }
            match &recorder.typing {
                RecorderTyping::Lossless(value) => {
                    recorders.lossless += 1;
                    if recorder.decision.retained {
                        recorders.retained_uninterpreted_leaves += value.summary.uninterpreted;
                    } else {
                        recorders.dropped_uninterpreted_leaves += value.summary.uninterpreted;
                    }
                }
                RecorderTyping::Unavailable(_) => recorders.unavailable += 1,
            }
        }
        CandidateInspection {
            validation: "native_import_candidate_only",
            payload_bytes: self.payload.len(),
            recorders,
            allocation: CandidateAllocationInspection {
                accounting: "conservative_owned_allocation_allowance_not_rss_or_peak_memory",
                charged_owned_bytes: self.owned_bytes,
                charged_typed_elements: self.typed_elements,
                configured_limits: self.limits,
                default_limits: CandidateLimits::default(),
                implementation_limits: CandidateLimits {
                    owned_bytes: MAX_CANDIDATE_OWNED_BYTES,
                    typed_elements: MAX_CANDIDATE_TYPED_ELEMENTS,
                },
                required_decode_limits: self.required_decode_limits,
                remaining_headroom: CandidateLimits {
                    owned_bytes: self.limits.owned_bytes - self.owned_bytes,
                    typed_elements: self.limits.typed_elements - self.typed_elements,
                },
            },
            world_imported: false,
            gameplay_ready: false,
        }
    }

    /// Only available when this candidate was decoded from the original envelope.
    pub fn envelope(&self) -> Option<&EnvelopeInspection> {
        self.envelope.as_ref()
    }
    pub fn staged(&self) -> &StagedProspectSaveState {
        &self.staged
    }
    pub fn root_values(&self) -> &StagedRootValues {
        &self.root_values
    }
    pub fn recorders(&self) -> &[DecodedRecorder] {
        &self.recorders
    }
    pub fn payload(&self) -> &[u8] {
        &self.payload
    }
    pub fn preserved(&self) -> &PreservedSection {
        &self.preserved
    }

    /// Read both retained player classes or return no records. This does not
    /// check gameplay mappings or authorize publishing a world.
    pub fn prepare_players(&self) -> Result<PreparedPlayerRecords<'_>> {
        PreparedPlayerRecords::read(&self.preserved, &self.payload)
    }

    /// Conservative retained allocation allowance; not measured heap use or RSS.
    pub fn owned_bytes(&self) -> usize {
        self.owned_bytes
    }
    /// Minimum successful limits under this implementation's sequential
    /// reservation policy; retained charges alone need not admit decoding.
    pub fn required_decode_limits(&self) -> CandidateLimits {
        self.required_decode_limits
    }
    pub fn typed_elements(&self) -> usize {
        self.typed_elements
    }
    pub(crate) fn root_references(&self) -> &ImportRootReferences {
        &self.root_references
    }
    pub fn recorder_bytes(&self, source_index: usize) -> Option<&[u8]> {
        self.recorders
            .get(source_index)
            .map(|r| &self.payload[r.record_span.clone()])
    }
    pub fn recorder_class_encoding(&self, source_index: usize) -> Option<&[u8]> {
        self.recorders
            .get(source_index)
            .map(|r| &self.payload[r.class_value_span.clone()])
    }
    pub fn recorder_binary_data(&self, source_index: usize) -> Option<&[u8]> {
        self.recorders
            .get(source_index)
            .map(|r| &self.payload[r.binary_data_span.clone()])
    }
}

/// A numeric projection only. The borrowed record retains field presence,
/// sentinel values and all state outside these four vitals.
pub struct PreparedCharacterVitals<'a> {
    pub recorder_index: usize,
    pub saved: &'a SavedPlayerCharacter,
    pub checkpoint: PlayerCheckpoint,
}

/// Caller-supplied native identity and baseline for one retained character.
/// The index is the original recorder position, including excluded records.
#[derive(Clone, Copy)]
pub struct PlayerAssignment {
    pub recorder_index: usize,
    pub key: PlayerKey,
    pub baseline: PlayerCheckpoint,
}

/// Position source for a complete batch of offline character assignments.
#[derive(Clone, Copy)]
pub enum CharacterPlacement {
    /// Keep each caller-supplied position.
    Baseline,
    /// Require every retained character's saved XYZ vector (F-1507).
    /// The caller must establish matching axes, origin, centimetres and
    /// character reference point. This does not check terrain or clearance.
    SavedLocationCm,
}

/// Offline checkpoint projection with its source and explicit assignments.
/// Other saved state, including controllers and bags, stays in the source.
pub struct PreparedPlayerCheckpoints<'a> {
    source: &'a PreservedSection,
    assignments: &'a [PlayerAssignment],
    snapshot: PlayerSnapshot,
}

impl<'a> PreparedPlayerCheckpoints<'a> {
    pub fn source(&self) -> &PreservedSection {
        self.source
    }

    pub fn assignments(&self) -> &'a [PlayerAssignment] {
        self.assignments
    }

    pub fn snapshot(&self) -> &PlayerSnapshot {
        &self.snapshot
    }

    pub(crate) fn into_snapshot(self) -> PlayerSnapshot {
        self.snapshot
    }
}

/// Private player state bound to the exact preserved source. Indices are
/// zero-based positions in its recorder array, before filtering. Keep
/// repeated identities and slots in saved order, without pairing the lists.
pub struct PreparedPlayerRecords<'a> {
    source: &'a PreservedSection,
    dropped: DroppedPlayerIndices,
    controllers: Vec<(usize, SavedPlayerController)>,
    controller_assignments: Vec<(usize, SavedControllerAssignments)>,
    characters: Vec<(usize, SavedPlayerCharacter)>,
    inventory_shapes: Vec<Option<crate::native_player_inventory::InventoryShape>>,
}

// Borrow the original UTF-16 spelling. Hash the same ASCII-only fold as
// names_match (F-663), including the exact units of malformed UTF-16.
#[derive(Eq)]
struct SavedId<'a>(&'a [u16]);

impl PartialEq for SavedId<'_> {
    fn eq(&self, other: &Self) -> bool {
        names_match(self.0, other.0)
    }
}

impl Hash for SavedId<'_> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.len().hash(state);
        for &unit in self.0 {
            let folded =
                u8::try_from(unit).map_or(unit, |byte| u16::from(byte.to_ascii_lowercase()));
            folded.hash(state);
        }
    }
}

/// All observations for a single saved player ID and slot. The original
/// recorder indices and spellings stay available even when IDs match.
/// A group grants no account authority and selects no winning record.
#[derive(Default)]
pub struct SavedPlayerGroup<'a> {
    pub controllers: Vec<&'a (usize, SavedPlayerController)>,
    pub characters: Vec<&'a (usize, SavedPlayerCharacter)>,
}

impl SavedPlayerGroup<'_> {
    pub(crate) fn first_index(&self) -> usize {
        self.controllers
            .first()
            .map_or(usize::MAX, |r| r.0)
            .min(self.characters.first().map_or(usize::MAX, |r| r.0))
    }
}

impl<'a> PreparedPlayerRecords<'a> {
    /// Rebuild from a verified section without the original envelope.
    pub fn from_preserved(source: &'a PreservedSection) -> Result<Self> {
        let payload = source.verified_payload()?;
        Self::read(source, &payload)
    }

    // Both entry points use the same strict staging and bounded component
    // readers. Only they can associate a payload with its source.
    fn read(source: &'a PreservedSection, payload: &[u8]) -> Result<Self> {
        let roots = read_root(payload, PROFILE)?;
        let staged =
            StagedPlayerRecorders::stage(&roots.tags, PROFILE, MAX_BOUNDED_COMPONENT_BYTES)?;
        let (controllers, controller_assignments) = staged
            .controller_states()?
            .into_iter()
            .map(|(index, identity, links)| ((index, identity), (index, links)))
            .unzip();
        // Check the original headers before discarding each tree. General
        // readback remains available even when native slot conversion cannot run.
        let (characters, inventory_shapes) = staged
            .characters_with(|index, character, tree| {
                (
                    (index, character),
                    crate::native_player_inventory::inventory_shape(tree).ok(),
                )
            })?
            .into_iter()
            .unzip();
        Ok(Self {
            source,
            dropped: staged.dropped_players()?,
            controllers,
            controller_assignments,
            characters,
            inventory_shapes,
        })
    }

    pub fn source(&self) -> &'a PreservedSection {
        self.source
    }

    pub fn controllers(&self) -> &[(usize, SavedPlayerController)] {
        &self.controllers
    }

    /// One set of saved links per retained controller, in source order.
    /// Use the original recorder index even when several controllers share an identity.
    pub fn controller_assignments(&self) -> &[(usize, SavedControllerAssignments)] {
        &self.controller_assignments
    }

    pub fn characters(&self) -> &[(usize, SavedPlayerCharacter)] {
        &self.characters
    }

    pub(crate) fn inventory_character(
        &self,
        index: usize,
        types: &crate::native_player_inventory::CharacterInventoryTypes<&str>,
    ) -> Result<&SavedPlayerCharacter> {
        let position = self
            .characters
            .binary_search_by_key(&index, |c| c.0)
            .ok()
            .context("expected a retained character")?;
        self.inventory_shapes[position]
            .as_ref()
            .context("unsupported character inventory fields")?
            .check(types)?;
        Ok(&self.characters[position].1)
    }

    /// Source indices of C025 controllers excluded by staging, in save order.
    pub fn dropped_controllers(&self) -> &[usize] {
        &self.dropped.controllers
    }

    /// Source indices of C026 characters excluded by staging, in save order.
    pub fn dropped_characters(&self) -> &[usize] {
        &self.dropped.characters
    }

    /// Apply the four shared C026 vitals to independently supplied checkpoints
    /// in retained source order. The caller supplies the bounds and placement.
    /// No account lookup, live attachment or publication takes place here.
    pub fn prepare_character_vitals(
        &self,
        context: &PlayerContext,
        baselines: &[(usize, PlayerCheckpoint)],
    ) -> Result<Vec<PreparedCharacterVitals<'_>>> {
        ensure!(
            baselines.len() == self.characters.len(),
            "expected one baseline per retained character"
        );
        let mut prepared = Vec::with_capacity(baselines.len());
        for (&(index, mut checkpoint), (ordinal, saved)) in baselines.iter().zip(&self.characters) {
            ensure!(index == *ordinal, "character baseline index mismatch");
            checkpoint.validate()?;
            context.check_rows(&checkpoint)?;

            // Omission and -1 leave the baseline intact (F-648, F-1063 from
            // 3.0.32). Refuse values that would need clamping.
            let state = &saved.state;
            ensure!(
                state.is_alive != Some(false),
                "saved death needs a transition"
            );
            let v = &mut checkpoint.vitals;
            for (field, level) in [
                (&mut v.health, state.health),
                (&mut v.oxygen, state.oxygen_level),
                (&mut v.water, state.water_level),
                (&mut v.food, state.food_level),
            ] {
                if let Some(value) = level.and_then(recorded_level) {
                    *field = value;
                }
            }
            ensure!(v.health > 0, "expected a living character");
            checkpoint.validate()?;
            prepared.push(PreparedCharacterVitals {
                recorder_index: index,
                saved,
                checkpoint,
            });
        }
        Ok(prepared)
    }

    /// Prepare a fresh checkpoint for every retained character in source order
    /// (F-1466, F-1494). Supply the encoded section digest used when assigning
    /// keys. The caller must establish account authority, the destination
    /// context and the baselines independently. No world is published.
    pub fn prepare_player_checkpoints<'b>(
        &'b self,
        source_sha256: [u8; 32],
        context: &PlayerContext,
        release: &ReleasePin,
        assignments: &'b [PlayerAssignment],
    ) -> Result<PreparedPlayerCheckpoints<'b>> {
        self.prepare_player_checkpoints_with_placement(
            source_sha256,
            context,
            release,
            assignments,
            CharacterPlacement::Baseline,
        )
    }

    /// Like [`Self::prepare_player_checkpoints`] with an explicit position
    /// source. Baselines must still be valid and remain unchanged.
    pub fn prepare_player_checkpoints_with_placement<'b>(
        &'b self,
        source_sha256: [u8; 32],
        context: &PlayerContext,
        release: &ReleasePin,
        assignments: &'b [PlayerAssignment],
        placement: CharacterPlacement,
    ) -> Result<PreparedPlayerCheckpoints<'b>> {
        ensure!(
            source_sha256 == self.source.encoded_sha256(),
            "player assignment source mismatch"
        );
        ensure!(
            assignments.len() == self.characters.len(),
            "expected one assignment per retained character"
        );
        PlayerSnapshot::check_capacity(assignments.len())?;
        let mut baselines = Vec::with_capacity(assignments.len());
        for (assignment, (ordinal, saved)) in assignments.iter().zip(&self.characters) {
            ensure!(
                assignment.key.slot == saved.chr_slot,
                "player slot mismatch at recorder {ordinal}"
            );
            baselines.push((assignment.recorder_index, assignment.baseline));
        }
        let mut prepared = self.prepare_character_vitals(context, &baselines)?;
        if let CharacterPlacement::SavedLocationCm = placement {
            // Staging guarantees unique scalar fields. Snapshot validation
            // checks the widened positions along with the projected vitals.
            for entry in &mut prepared {
                let index = entry.recorder_index;
                let position =
                    entry.saved.state.location.with_context(|| {
                        format!("missing character location at recorder {index}")
                    })?;
                entry.checkpoint.location_cm = position.map(f64::from);
            }
        }
        let snapshot = PlayerSnapshot::from_checkpoints(
            context.clone(),
            release,
            assignments
                .iter()
                .zip(prepared)
                .map(|(a, p)| (a.key, p.checkpoint)),
        )?;
        Ok(PreparedPlayerCheckpoints {
            source: self.source,
            assignments,
            snapshot,
        })
    }

    /// Group retained records by signed slot and saved ID as in native
    /// restore (F-949, carried from 3.0.32). Groups follow first occurrence.
    /// Each list stays in source order, including repeats and unmatched records.
    pub fn roster(&self) -> Vec<SavedPlayerGroup<'_>> {
        let mut groups = HashMap::<_, SavedPlayerGroup<'_>>::new();
        for record @ (_, player) in &self.controllers {
            groups
                .entry((player.chr_slot, SavedId(&player.player_id)))
                .or_default()
                .controllers
                .push(record);
        }
        for record @ (_, player) in &self.characters {
            groups
                .entry((player.chr_slot, SavedId(&player.player_id)))
                .or_default()
                .characters
                .push(record);
        }
        let mut ordered: Vec<_> = groups.into_values().collect();
        ordered.sort_unstable_by_key(SavedPlayerGroup::first_index);
        ordered
    }
}

impl fmt::Debug for DecodedImportCandidate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DecodedImportCandidate")
            .field("recorders", &self.recorders.len())
            .field("payload_bytes", &self.payload.len())
            .field("owned_bytes", &self.owned_bytes)
            .finish_non_exhaustive()
    }
}
impl fmt::Debug for DecodedRecorder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DecodedRecorder")
            .field("source_index", &self.source_index)
            .field("retained", &self.decision.retained)
            .field("lossless", &self.typing.lossless().is_some())
            .finish_non_exhaustive()
    }
}
