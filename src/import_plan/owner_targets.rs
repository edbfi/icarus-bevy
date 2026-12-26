//! Verify fixed placements and restored controller targets against saved
//! identities, and prepare opt-in inert C001 owners in memory.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    sync::Arc,
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use crate::{
    experimental::{
        archive::{ByteOrder, read_string_frame},
        component::{MAX_BOUNDED_COMPONENT_BYTES, read_base_component_with_limit},
        restore_rules::OwnerResolvePolicy,
        tagged::{TagKind, TagProfile, is_name, read_framed_header},
        typed_value::{Scalar, TypedTree, Value},
    },
    import_candidate::{
        DecodedImportCandidate, DecodedRecorder, PreparedPlayerCheckpoints, PreparedPlayerRecords,
    },
    native_import::{
        AuthoredCoordinatesV1, C001_INERT_METADATA_FORMAT, C001InertAdapter, C001InertBindingsV1,
        C001InertInspection, C001PlacementBindingV1, CompiledC001InertBindings,
        SemanticImportCategory, SemanticImportError, c001_source::header_valid,
        is_inert_c001_class, prepare_c001_inert_import,
    },
    native_lifecycle::{
        LifecycleSnapshot, OwnerHandle, PreparedRestore, Presence, RecorderKind, RecorderSource,
        ResolvePolicy, RestoreBatch, RestoreDisposition, RestoreRecorder, SpawnComponent,
        prepare_owner_restore,
    },
    native_players::PlayerKey,
    native_world::{
        CompiledNativeCatalog, MAX_NATIVE_PLACEMENTS, placement_domain_id, validate_key,
    },
    simulation::{DomainId, SNAPSHOT_SCHEMA_LIFECYCLE, WorldSnapshot},
};

use super::{
    ACTOR_CLASS, ACTOR_PATH, ContentCatalog, ImportBlocker, ImportIssueCategory, IssueCollector,
    OBJECT_NAME, is_none, owner_resolution, plan_decoded_import, world_catalog::reference,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct NativeMapFile {
    catalog_id: String,
    map: String,
    prepare: Option<InertPreparationContract>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct InertPreparationContract {
    adapter: C001InertAdapter,
    expected_payload_sha256: String,
    coordinates: AuthoredCoordinatesV1,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct NativeOwnerFile {
    object_name: String,
    icarus_guid: i32,
    class: String,
    placement: String,
}

#[derive(Clone)]
struct Binding {
    class: Vec<u16>,
    object_name: Vec<u16>,
    guid: i32,
    native_class: String,
    placement: String,
}

#[derive(Clone)]
pub(super) struct NativeOwnerBindings {
    catalog_id: String,
    map: String,
    owners: BTreeMap<Vec<u16>, Binding>,
    prepare: Option<InertPreparationContract>,
}

impl NativeOwnerBindings {
    pub(super) fn compile(file: NativeMapFile) -> Result<Self> {
        ensure!(
            crate::native_import::digest_valid(&file.catalog_id),
            "native catalog identity must be lowercase SHA-256"
        );
        if let Some(contract) = &file.prepare {
            ensure!(
                crate::native_import::digest_valid(&contract.expected_payload_sha256),
                "C001 payload identity must be lowercase SHA-256"
            );
        }
        validate_key(&file.map)?;
        Ok(Self {
            catalog_id: file.catalog_id,
            map: file.map,
            owners: BTreeMap::new(),
            prepare: file.prepare,
        })
    }

    pub(super) fn add(&mut self, class: &[u16], path: &[u16], file: NativeOwnerFile) -> Result<()> {
        ensure!(
            self.owners.len() < MAX_NATIVE_PLACEMENTS,
            "native owner binding count exceeds placement limit"
        );
        validate_key(&file.class)?;
        validate_key(&file.placement)?;
        let object_name = reference(&file.object_name)?;
        ensure!(
            file.icarus_guid > 0
                && [class, path, &object_name]
                    .into_iter()
                    .all(valid_identity_name),
            "native binding requires exact source names and a positive GUID"
        );
        ensure!(
            self.owners
                .insert(
                    path.to_vec(),
                    Binding {
                        class: class.to_vec(),
                        object_name,
                        guid: file.icarus_guid,
                        native_class: file.class,
                        placement: file.placement,
                    },
                )
                .is_none(),
            "native binding source path is repeated"
        );
        Ok(())
    }
}

#[derive(Debug, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum C001PreparationPlan {
    BlockedByPlan,
    Rejected,
    Prepared { inspection: C001InertInspection },
}

const RECORDER_CLASS: &str = "ComponentClassName";

pub(super) fn prepare(
    candidate: &DecodedImportCandidate,
    source_map: &[u16],
    bindings: &NativeOwnerBindings,
    catalog: Option<&Arc<CompiledNativeCatalog>>,
    targets: &NativeOwnerTargetPlan,
    blockers: &mut Vec<ImportBlocker>,
    issues: &mut IssueCollector,
) -> Option<C001PreparationPlan> {
    let contract = bindings.prepare.as_ref()?;
    let status = if blockers.is_empty() {
        let error =
            match prepare_verified(candidate, source_map, bindings, catalog, targets, contract) {
                Ok(inspection) => return Some(C001PreparationPlan::Prepared { inspection }),
                Err(error) => error,
            };
        blockers.push(ImportBlocker::C001InertPreparation {
            category: error.category,
        });
        if error.field != RECORDER_CLASS {
            issues.push(
                error.recorder_index,
                error.field,
                ImportIssueCategory::C001InertPreparation,
            );
        }
        C001PreparationPlan::Rejected
    } else {
        C001PreparationPlan::BlockedByPlan
    };

    // Class support is known even if a different check stopped preparation.
    // Report the first class rejection here too, so each ordinal counts once.
    let mut unsupported = 0;
    for recorder in candidate.recorders() {
        if recorder.decision().retained && !is_inert_c001_class(recorder.class_units()) {
            unsupported += 1;
            issues.push(
                Some(recorder.source_index()),
                RECORDER_CLASS,
                ImportIssueCategory::C001InertPreparation,
            );
        }
    }
    issues.report.unsupported_c001_inert_recorders = std::num::NonZeroUsize::new(unsupported);
    Some(status)
}

fn prepare_verified(
    candidate: &DecodedImportCandidate,
    source_map: &[u16],
    bindings: &NativeOwnerBindings,
    catalog: Option<&Arc<CompiledNativeCatalog>>,
    targets: &NativeOwnerTargetPlan,
    contract: &InertPreparationContract,
) -> Result<C001InertInspection, SemanticImportError> {
    use SemanticImportCategory::{Binding, Limit, Validation};
    let error = |recorder_index, field, category| SemanticImportError {
        recorder_index,
        field,
        category,
    };
    let catalog = catalog.ok_or_else(|| error(None, "native_catalog_id", Binding))?;
    if candidate.recorders().len() > MAX_NATIVE_PLACEMENTS {
        return Err(error(None, "recorders", Limit));
    }
    let mut owners = Vec::with_capacity(targets.links.len());
    let mut placements = BTreeSet::new();
    let mut links = targets.links.iter();
    for recorder in candidate
        .recorders()
        .iter()
        .filter(|r| r.decision().retained)
    {
        let index = Some(recorder.source_index());
        if !is_inert_c001_class(recorder.class_units()) {
            return Err(error(
                index,
                RECORDER_CLASS,
                SemanticImportCategory::Unsupported,
            ));
        }
        let link = links
            .next()
            .filter(|link| link.recorder_index == recorder.source_index())
            .ok_or_else(|| error(index, "owner.native_target", Binding))?;
        if !placements.insert(link.target.domain_id) {
            return Err(error(index, "owner.identity", Binding));
        }
        let identity = recorder
            .typing()
            .lossless()
            .and_then(|(component, _)| identity_fields(&component.tree).exact())
            .ok_or_else(|| error(index, "owner.identity", Validation))?;
        let binding = bindings
            .owners
            .get(identity.path)
            .ok_or_else(|| error(index, "owner.binding", Validation))?;
        owners.push(C001PlacementBindingV1 {
            source_actor_class: binding.class.clone(),
            source_actor_path: identity.path.to_vec(),
            source_object_name: binding.object_name.clone(),
            source_icarus_guid: binding.guid,
            native_placement: link.target.placement.clone(),
            native_class: link.target.class.clone(),
        });
    }

    if links.next().is_some() {
        return Err(error(None, "owners", Validation));
    }

    let compiled = CompiledC001InertBindings::compile(C001InertBindingsV1 {
        format: C001_INERT_METADATA_FORMAT,
        expected_payload_sha256: contract.expected_payload_sha256.clone(),
        native_catalog_id: bindings.catalog_id.clone(),
        source_map: source_map.to_vec(),
        native_map: bindings.map.clone(),
        coordinates: contract.coordinates,
        owners,
    })
    .map_err(|cause| {
        // Binding compilation preserves FileTooLarge from serialized_bound so an
        // oversized owner declaration is reported as a limit on the owners field.
        let category = if cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io| io.kind() == std::io::ErrorKind::FileTooLarge)
        {
            Limit
        } else {
            Binding
        };
        error(None, "owners", category)
    })?;
    let prepared = match contract.adapter {
        C001InertAdapter::C001InertPlacementV1 => {
            prepare_c001_inert_import(candidate, Arc::clone(catalog), &compiled)?
        }
    };
    let metadata = prepared
        .snapshot()
        .native_import
        .as_ref()
        .ok_or_else(|| error(None, "owners", Validation))?;
    if metadata.owners.len() != targets.links.len() {
        return Err(error(None, "owners", Validation));
    }
    for (owner, link) in metadata.owners.iter().zip(&targets.links) {
        if owner.source_index != link.recorder_index
            || owner.id != link.target.domain_id
            || owner.native_class != link.target.class
            || owner.native_placement != link.target.placement
            || metadata.native_map != link.target.map
        {
            return Err(error(
                Some(link.recorder_index),
                "owner.native_target",
                Validation,
            ));
        }
    }
    Ok(prepared.inspection())
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct NativeOwnerTargetPlan {
    /// Canonical identity of the supplied compiled catalog, even on a pin mismatch.
    pub catalog_id: Option<String>,
    /// Zero-based index in the verified catalog's sorted map keys.
    pub native_map_index: Option<usize>,
    /// Exact repeated observations can link more than one recorder to the same DomainId.
    pub links: Vec<NativeOwnerLink>,
    pub unresolved_recorders: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct NativeOwnerLink {
    /// Original zero-based recorder ordinal, including gaps left by staging.
    pub recorder_index: usize,
    pub owner_policy: &'static str,
    pub target: NativeOwnerTarget,
}

/// A compiled placement identity. Native keys stay available to Rust callers
/// and private in reports, since an operator could reuse a source spelling.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct NativeOwnerTarget {
    #[serde(skip_serializing)]
    pub map: String,
    #[serde(skip_serializing)]
    pub class: String,
    #[serde(skip_serializing)]
    pub placement: String,
    pub domain_id: DomainId,
}

impl fmt::Debug for NativeOwnerTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NativeOwnerTarget")
            .field("domain_id", &self.domain_id)
            .finish_non_exhaustive()
    }
}

/// A caller declares the role of an exact class in the compiled native catalog.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ControllerTargetRole {
    DropshipSpawn,
    Dropship,
    Gravestone,
}

/// A fixed placement is scoped to the batch's catalog and map. It carries
/// no authority to attach a player or to use a live actor.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ControllerTarget {
    Omitted,
    Unassigned,
    Placement {
        recorder_index: usize,
        domain_id: DomainId,
    },
}

/// A saved assignment can identify a source actor even when its policy
/// prevents fixed placement. The match establishes no role or ownership.
#[derive(Clone, Copy)]
pub enum SavedControllerTarget<'a> {
    Omitted,
    Unassigned,
    Actor(&'a DecodedRecorder),
}

pub struct ControllerLinks<T = ControllerTarget> {
    pub recorder_index: usize,
    pub dropship_spawn: T,
    pub dropship: T,
    pub gravestone: T,
}

/// Follow the original C025 assignments in source order without a world
/// catalog. Every nonzero ID must name one retained actor (F-1465).
/// Nothing is returned if any controller or target fails validation.
pub fn prepare_saved_controller_links(
    candidate: &DecodedImportCandidate,
) -> Result<Vec<ControllerLinks<SavedControllerTarget<'_>>>> {
    controller_links(candidate, &candidate.prepare_players()?, |target, _| {
        Ok(target)
    })
}

/// All retained controllers in source order, with the original player
/// records and assignments bound to the same preserved section.
pub struct PreparedControllerLinks<'a> {
    pub players: PreparedPlayerRecords<'a>,
    pub catalog_id: String,
    pub native_map_index: usize,
    pub links: Vec<ControllerLinks>,
}

fn target_roles<'a>(
    native: &CompiledNativeCatalog,
    roles: &[(&'a str, ControllerTargetRole)],
) -> Result<BTreeMap<&'a str, ControllerTargetRole>> {
    let mut classes = BTreeMap::new();
    for &(key, role) in roles {
        ensure!(
            native.class(key).is_some() && classes.insert(key, role).is_none(),
            "unknown or repeated controller target class"
        );
    }
    Ok(classes)
}

/// Resolve C025 assignments only against observed, verified native owners.
/// A caller supplies the target roles for this catalog. A saved number alone
/// cannot establish a role (F-1465, historical 3.0.39 inputs).
pub fn prepare_controller_links<'a>(
    candidate: &'a DecodedImportCandidate,
    catalog: &ContentCatalog,
    roles: &[(&str, ControllerTargetRole)],
) -> Result<PreparedControllerLinks<'a>> {
    let native = catalog
        .native_world
        .as_ref()
        .context("missing native catalog")?;
    let classes = target_roles(native, roles)?;
    let plan = plan_decoded_import(candidate, catalog)?;
    ensure!(
        plan.importable,
        "controller links require a passing import plan"
    );
    let targets = plan
        .native_owner_targets
        .context("missing native owner bindings")?;
    let native_map_index = targets.native_map_index.context("missing native map")?;
    let players = candidate.prepare_players()?;
    let links = controller_links(candidate, &players, |saved, role| {
        let index = match saved {
            SavedControllerTarget::Omitted => return Ok(ControllerTarget::Omitted),
            SavedControllerTarget::Unassigned => return Ok(ControllerTarget::Unassigned),
            SavedControllerTarget::Actor(actor) => actor.source_index(),
        };
        let position = targets
            .links
            .binary_search_by_key(&index, |link| link.recorder_index)
            .map_err(|_| anyhow::anyhow!("controller target has no native placement"))?;
        let target = &targets.links[position].target;
        ensure!(
            classes.get(target.class.as_str()) == Some(&role),
            "controller target role mismatch"
        );
        Ok(ControllerTarget::Placement {
            recorder_index: index,
            domain_id: target.domain_id,
        })
    })?;
    Ok(PreparedControllerLinks {
        players,
        catalog_id: native.identity().to_owned(),
        native_map_index,
        links,
    })
}

/// A handle identifies one incarnation within the supplied snapshot only.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum RestoredControllerTarget {
    Omitted,
    Unassigned,
    Owner {
        recorder_index: usize,
        owner: OwnerHandle,
    },
}

/// Offline links for one checked world and one fresh checkpoint batch.
/// A caller-supplied key does not establish account or gameplay ownership.
pub struct AssignedControllerLinks {
    by_player: Vec<(PlayerKey, ControllerLinks<RestoredControllerTarget>)>,
}

impl AssignedControllerLinks {
    /// Require both the assigned native key and its fresh player ID.
    pub fn get(
        &self,
        key: PlayerKey,
        player_id: u64,
    ) -> Option<&ControllerLinks<RestoredControllerTarget>> {
        let index = usize::try_from(player_id.checked_sub(1)?).ok()?;
        let (assigned, links) = self.by_player.get(index)?;
        (*assigned == key).then_some(links)
    }

    fn bind(
        RespawnLinks { players, links }: RespawnLinks<'_, RestoredControllerTarget>,
        checkpoints: &PreparedPlayerCheckpoints<'_>,
    ) -> Result<Self> {
        ensure!(!links.is_empty(), "no retained controllers");
        let mut controllers: BTreeMap<_, _> = links
            .into_iter()
            .map(|link| (link.recorder_index, link))
            .collect();
        let mut characters = BTreeMap::new();
        // Roster equality (F-663, unscoped; F-949, 3.0.32) is a join
        // condition only. Never break ties by source order.
        for group in players.roster() {
            let ([controller], [character]) =
                (group.controllers.as_slice(), group.characters.as_slice())
            else {
                anyhow::bail!(
                    "expected one controller and one character for saved identity at recorder {}",
                    group.first_index()
                );
            };
            let index = controller.0;
            let id = &controller.1.player_id;
            ensure!(
                !id.is_empty() && char::decode_utf16(id.iter().copied()).all(|unit| unit.is_ok()),
                "invalid saved player ID at controller recorder {index}"
            );
            let link = controllers
                .remove(&index)
                .with_context(|| format!("missing links for controller recorder {index}"))?;
            characters.insert(character.0, link);
        }
        // Fresh IDs follow assignment order, even though the checkpoint
        // snapshot stores records in key order (F-1497).
        let mut by_player = Vec::with_capacity(checkpoints.assignments().len());
        for assignment in checkpoints.assignments() {
            let index = assignment.recorder_index;
            let link = characters
                .remove(&index)
                .with_context(|| format!("missing controller for character recorder {index}"))?;
            by_player.push((assignment.key, link));
        }
        let assigned = Self { by_player };
        ensure!(
            checkpoints
                .snapshot()
                .records
                .iter()
                .all(|record| assigned.get(record.key, record.id).is_some()),
            "controller checkpoint identity mismatch"
        );
        Ok(assigned)
    }
}

/// Join a complete, unambiguous saved roster to restored handles (F-1535)
/// and caller-assigned checkpoints from the exact same preserved section.
/// This read-only view is valid only for the supplied snapshot and batch.
pub fn prepare_assigned_controller_links(
    snapshot: &WorldSnapshot,
    catalog: &ContentCatalog,
    roles: &[(&str, ControllerTargetRole)],
    expected_payload_sha256: [u8; 32],
    expected_lifecycle_id: &str,
    checkpoints: &PreparedPlayerCheckpoints<'_>,
) -> Result<AssignedControllerLinks> {
    let source = snapshot
        .preserved_prospect
        .as_ref()
        .context("missing preserved prospect")?;
    ensure!(
        source.encoded_sha256() == checkpoints.source().encoded_sha256(),
        "controller checkpoint source mismatch"
    );
    with_restored_controller_links(
        snapshot,
        catalog,
        roles,
        expected_payload_sha256,
        expected_lifecycle_id,
        |mapped| AssignedControllerLinks::bind(mapped, checkpoints),
    )
}

/// Join saved assignments (F-1532) to the latest schema-7 restore (F-923).
/// Check the declared mapping and the current incarnation for every target.
/// This read-only lookup proves neither the origin of the restore commands
/// nor the gameplay meaning of the caller's roles.
pub fn prepare_restored_controller_links(
    snapshot: &WorldSnapshot,
    catalog: &ContentCatalog,
    roles: &[(&str, ControllerTargetRole)],
    expected_payload_sha256: [u8; 32],
    expected_lifecycle_id: &str,
) -> Result<Vec<ControllerLinks<RestoredControllerTarget>>> {
    with_restored_controller_links(
        snapshot,
        catalog,
        roles,
        expected_payload_sha256,
        expected_lifecycle_id,
        |mapped| Ok(mapped.links),
    )
}

fn with_restored_controller_links<T>(
    snapshot: &WorldSnapshot,
    catalog: &ContentCatalog,
    roles: &[(&str, ControllerTargetRole)],
    expected_payload_sha256: [u8; 32],
    expected_lifecycle_id: &str,
    finish: impl FnOnce(RespawnLinks<'_, RestoredControllerTarget>) -> Result<T>,
) -> Result<T> {
    let lifecycle = controller_lifecycle(snapshot, expected_lifecycle_id)?;
    let completed = lifecycle
        .completed
        .as_ref()
        .context("missing completed restore")?;
    let candidate = controller_source(snapshot, expected_payload_sha256)?;
    let mapped = map_respawn_targets(&candidate, lifecycle, catalog, roles, |target| {
        use RestoredControllerTarget::{Omitted, Owner, Unassigned};
        let (actor, binding, rank) = match target {
            RespawnTarget::Omitted => return Ok(Omitted),
            RespawnTarget::Unassigned => return Ok(Unassigned),
            RespawnTarget::Actor {
                actor,
                binding,
                rank,
            } => (actor, binding, rank),
        };
        // Snapshot validation checks the sorted outcomes against the live
        // slots, including the component GUID and current owner incarnation.
        let id = placement_domain_id(rank);
        let index = completed
            .outcomes
            .binary_search_by_key(&id, |o| o.target)
            .map_err(|_| anyhow::anyhow!("controller target absent from latest restore"))?;
        let outcome = &completed.outcomes[index];
        ensure!(
            outcome.guid == binding.guid
                && outcome.policy == ResolvePolicy::RespawnOnly
                && matches!(
                    outcome.disposition,
                    RestoreDisposition::Spawned | RestoreDisposition::Replaced
                ),
            "controller target restore mismatch"
        );
        Ok(Owner {
            recorder_index: actor.source_index(),
            owner: outcome.owner,
        })
    })?;
    finish(mapped)
}

/// Stage the first schema-7 restore of the distinct actors assigned by the
/// saved controllers. Only authored C001 poses already in the native frame
/// qualify. As with the lookup (F-1535), roles come from the caller. This
/// does not prepare unrelated records or authorize world publication.
pub fn prepare_controller_target_restore(
    snapshot: &WorldSnapshot,
    catalog: &ContentCatalog,
    roles: &[(&str, ControllerTargetRole)],
    expected_payload_sha256: [u8; 32],
    expected_lifecycle_id: &str,
    coordinates: AuthoredCoordinatesV1,
) -> Result<PreparedRestore> {
    use crate::native_import::c001_source::{validate_controller_root, validate_source_headers};

    let AuthoredCoordinatesV1::RightHandedZUpMetersQuatXyzwWorldSpace = coordinates;
    let lifecycle = controller_lifecycle(snapshot, expected_lifecycle_id)?;
    ensure!(
        lifecycle.restore_sequence == 0 && lifecycle.completed.is_none(),
        "controller targets require an initial restore"
    );
    let candidate = controller_source(snapshot, expected_payload_sha256)?;
    validate_controller_root(candidate.root_values())?;
    validate_source_headers(candidate.payload())?;
    validate_controller_headers(&candidate)?;
    let mut commands = BTreeMap::new();
    map_respawn_targets(&candidate, lifecycle, catalog, roles, |target| {
        if let RespawnTarget::Actor {
            actor,
            binding,
            rank,
        } = target
        {
            // A spawn can serve multiple controllers. Every assignment still
            // checks its role and placement before sharing the command.
            let index = actor.source_index();
            if let std::collections::btree_map::Entry::Vacant(slot) = commands.entry(index) {
                ensure!(
                    catalog
                        .native_world
                        .as_deref()
                        .and_then(|native| native.class(&binding.native_class))
                        .is_some_and(|class| class.variables.is_empty()),
                    "target recorder {index} requires a class without variables"
                );
                let command = target_command(
                    &candidate,
                    actor,
                    binding,
                    lifecycle
                        .definition
                        .slots
                        .get(rank)
                        .context("missing target slot")?,
                )
                .with_context(|| format!("target recorder {index}"))?;
                slot.insert(command);
            }
        }
        Ok(())
    })?;
    ensure!(!commands.is_empty(), "no assigned controller targets");
    let batch = RestoreBatch {
        lifecycle_id: lifecycle.lifecycle_id.clone(),
        sequence: 1,
        recorders: commands.into_values().collect(),
    };
    prepare_owner_restore(snapshot, &batch)
}

// Only restoration interprets these fields as instructions to spawn actors.
// Keep the read-only lookup compatible with losslessly preserved extensions.
fn validate_controller_headers(candidate: &DecodedImportCandidate) -> Result<()> {
    for controller in candidate.recorders().iter().filter(|record| {
        record.decision().retained && is_name(record.class_units(), super::CONTROLLER_RECORDER)
    }) {
        let index = controller.source_index();
        crate::native_import::c001_source::validate_wrapper(
            candidate
                .recorder_bytes(index)
                .context("missing controller wrapper")?,
            index,
        )?;
        let (component, _) = controller
            .typing()
            .lossless()
            .with_context(|| format!("controller recorder {index} requires lossless typing"))?;
        for field in &component.tree.properties {
            let category = if super::ControllerAssignment::from_name(&field.name).is_some() {
                "assignment"
            } else if is_name(&field.name, "PlayerRecorderVersion") {
                "version"
            } else if is_name(&field.name, "PlayerCharacterID") {
                let Value::TaggedStruct { tree, .. } = &field.value else {
                    anyhow::bail!("controller recorder {index} identity structure");
                };
                for (ordinal, inner) in tree.properties.iter().enumerate() {
                    ensure!(
                        header_valid(&inner.header, inner.kind),
                        "controller recorder {index} identity field {ordinal} header"
                    );
                }
                "identity"
            } else {
                continue;
            };
            ensure!(
                header_valid(&field.header, field.kind),
                "controller recorder {index} {category} header"
            );
        }
    }
    Ok(())
}

fn target_command(
    candidate: &DecodedImportCandidate,
    actor: &DecodedRecorder,
    binding: &Binding,
    slot: &crate::native_lifecycle::SlotDeclaration,
) -> Result<RestoreRecorder> {
    use crate::native_import::c001_source::{
        C001SourceProfile, canonical_source_string, source_owner, validate_wrapper,
    };
    let index = actor.source_index();
    ensure!(
        slot.initial_presence == Presence::Absent
            && slot.recorder_kind == RecorderKind::SpatialStateV1
            && slot.spawn_component == SpawnComponent::DeclaredKind,
        "controller target requires an absent spatial slot with a declared component"
    );
    ensure!(
        is_inert_c001_class(actor.class_units())
            && candidate
                .recorder_class_encoding(index)
                .is_some_and(|bytes| canonical_source_string(bytes, actor.class_units()))
            && !actor.decision().reset_rocket_spawn
            && !actor.decision().physics_dynamic_tree,
        "unsupported controller target class or restore decision"
    );
    ensure!(
        actor
            .typing()
            .lossless()
            .is_some_and(|(_, summary)| summary.uninterpreted == 0),
        "unsupported controller target fields"
    );
    validate_wrapper(
        candidate
            .recorder_bytes(index)
            .context("missing target wrapper")?,
        index,
    )?;
    let source = source_owner(
        candidate
            .recorder_binary_data(index)
            .context("missing target component")?,
        index,
        C001SourceProfile::AuthoredOwnersV1,
    )?;
    ensure!(
        source.effective_policy() == OwnerResolvePolicy::RespawnOnly
            && source.guid == binding.guid
            && source.object_name == binding.object_name
            && source.actor_class == binding.class,
        "controller target source mismatch"
    );
    Ok(RestoreRecorder {
        guid: source.guid,
        kind: RecorderKind::SpatialStateV1,
        target_placement: binding.placement.clone(),
        owner_name: source.object_name,
        policy: ResolvePolicy::RespawnOnly,
        source: RecorderSource::Detached {
            expected_prior_binding: None,
        },
        create_if_missing: false,
        expected_presence: Presence::Absent,
        expected_incarnation: 0,
        transform: source.transform,
        variables: vec![],
    })
}

fn controller_lifecycle<'a>(
    snapshot: &'a WorldSnapshot,
    expected_lifecycle_id: &str,
) -> Result<&'a LifecycleSnapshot> {
    ensure!(
        snapshot.schema_version == SNAPSHOT_SCHEMA_LIFECYCLE,
        "controller targets require schema 7"
    );
    snapshot.validate()?;
    let lifecycle = snapshot
        .native_lifecycle
        .as_ref()
        .context("missing lifecycle")?;
    ensure!(
        lifecycle.lifecycle_id == expected_lifecycle_id,
        "lifecycle identity mismatch"
    );
    Ok(lifecycle)
}

fn controller_source(
    snapshot: &WorldSnapshot,
    expected_payload_sha256: [u8; 32],
) -> Result<DecodedImportCandidate> {
    let source = snapshot
        .preserved_prospect
        .as_ref()
        .context("missing preserved prospect")?;
    ensure!(
        source.payload_sha256() == expected_payload_sha256,
        "prospect identity mismatch"
    );
    DecodedImportCandidate::from_preserved(Arc::clone(source))
}

enum RespawnTarget<'a> {
    Omitted,
    Unassigned,
    Actor {
        actor: &'a DecodedRecorder,
        binding: &'a Binding,
        rank: usize,
    },
}

struct RespawnLinks<'a, T> {
    players: PreparedPlayerRecords<'a>,
    links: Vec<ControllerLinks<T>>,
}

fn map_respawn_targets<'a, T>(
    candidate: &'a DecodedImportCandidate,
    lifecycle: &LifecycleSnapshot,
    catalog: &ContentCatalog,
    roles: &[(&str, ControllerTargetRole)],
    mut map: impl FnMut(RespawnTarget<'_>) -> Result<T>,
) -> Result<RespawnLinks<'a, T>> {
    let native = catalog
        .native_world
        .as_deref()
        .context("missing native catalog")?;
    let bindings = catalog
        .world
        .as_ref()
        .and_then(|world| {
            world.native_owner_bindings(&candidate.root_references().prospect_map_name)
        })
        .context("missing owner bindings for source map")?;
    ensure!(
        bindings.catalog_id == native.identity()
            && bindings.catalog_id == lifecycle.definition.native_catalog_id
            && bindings.map == lifecycle.definition.map
            && bindings.prepare.is_none(),
        "incompatible controller target mapping"
    );
    let classes = target_roles(native, roles)?;
    let claims = owner_claims(candidate, bindings)?;
    // Detached restore searches absent slots too, so an explicit placement
    // cannot disambiguate a repeated name. Names fold ASCII case (F-663,
    // historical).
    let mut names = BTreeMap::new();
    for (rank, slot) in lifecycle.definition.slots.iter().enumerate() {
        names
            .entry(super::fold_case(&slot.owner_name))
            .and_modify(|rank| *rank = None)
            .or_insert(Some(rank));
    }

    let players = candidate.prepare_players()?;
    let links = controller_links(candidate, &players, |saved, role| {
        let actor = match saved {
            SavedControllerTarget::Omitted => return map(RespawnTarget::Omitted),
            SavedControllerTarget::Unassigned => return map(RespawnTarget::Unassigned),
            SavedControllerTarget::Actor(actor) => actor,
        };
        let binding = claims.respawn_binding(actor)?;
        ensure!(
            classes.get(binding.native_class.as_str()) == Some(&role),
            "controller target role mismatch"
        );
        let rank = native
            .placement_rank(&bindings.map, &binding.native_class, &binding.placement)
            .context("unknown controller target placement")?;
        ensure!(
            names.get(&super::fold_case(&binding.object_name)) == Some(&Some(rank)),
            "missing or ambiguous controller target owner name"
        );
        map(RespawnTarget::Actor {
            actor,
            binding,
            rank,
        })
    })?;
    Ok(RespawnLinks { players, links })
}

fn controller_targets<'a>(
    candidate: &'a DecodedImportCandidate,
) -> Result<impl Fn(i32) -> Option<&'a DecodedRecorder>> {
    // Generic planning allows repeated observations of one owner. For a
    // controller link require a unique source ordinal, including direct
    // recorders in the ambiguity check even though they have no placement.
    let mut observations = BTreeMap::new();
    for recorder in candidate
        .recorders()
        .iter()
        .filter(|r| r.decision().retained)
    {
        let (component, _) = recorder
            .typing()
            .lossless()
            .with_context(|| format!("untyped recorder {}", recorder.source_index()))?;
        if let Some(guid) = owner_guid(&component.tree)
            .with_context(|| format!("recorder {} owner.guid", recorder.source_index()))?
        {
            observations
                .entry(guid)
                .and_modify(|actor| *actor = None)
                .or_insert(Some(recorder));
        }
    }
    Ok(move |uid| {
        observations
            .get(&uid)
            .copied()
            .flatten()
            .filter(|r| r.defaults().is_some_and(|d| d.is_actor_recorder))
    })
}

fn controller_links<'a, T>(
    candidate: &'a DecodedImportCandidate,
    players: &PreparedPlayerRecords<'_>,
    mut bind: impl FnMut(SavedControllerTarget<'a>, ControllerTargetRole) -> Result<T>,
) -> Result<Vec<ControllerLinks<T>>> {
    let target = controller_targets(candidate)?;
    let mut resolve = |uid, role| {
        // Historical C025 stitching skips zero (F-648, F-650). Keep omission
        // distinct and refuse any nonzero value without a verified target.
        let Some(uid) = uid else {
            return bind(SavedControllerTarget::Omitted, role);
        };
        if uid == 0 {
            return bind(SavedControllerTarget::Unassigned, role);
        }
        let actor = target(uid).context("missing or ambiguous controller target")?;
        bind(SavedControllerTarget::Actor(actor), role)
    };
    let mut links = Vec::with_capacity(players.controllers().len());
    for (index, saved) in players.controller_assignments() {
        links.push(ControllerLinks {
            recorder_index: *index,
            dropship_spawn: resolve(
                saved.dropship_spawn_uid,
                ControllerTargetRole::DropshipSpawn,
            )
            .with_context(|| format!("controller recorder {index} dropship_spawn"))?,
            dropship: resolve(saved.dropship_uid, ControllerTargetRole::Dropship)
                .with_context(|| format!("controller recorder {index} dropship"))?,
            gravestone: resolve(saved.gravestone_uid, ControllerTargetRole::Gravestone)
                .with_context(|| format!("controller recorder {index} gravestone"))?,
        });
    }
    Ok(links)
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct SourceIdentity<'a> {
    class: &'a [u16],
    path: &'a [u16],
    object_name: &'a [u16],
    guid: i32,
}

/// Keep an exact claim, or mark the key ambiguous when observations disagree.
fn claim<'a, K: Ord>(
    claims: &mut BTreeMap<K, Option<SourceIdentity<'a>>>,
    key: K,
    identity: Option<SourceIdentity<'a>>,
) {
    claims
        .entry(key)
        .and_modify(|prior| {
            if *prior != identity {
                *prior = None;
            }
        })
        .or_insert(identity);
}

fn valid_identity_name(units: &[u16]) -> bool {
    !units.is_empty() && units.len() <= super::MAX_CATALOG_REFERENCE_UNITS && !is_none(units)
}

// Staging supplies the effective policy, including constructor defaults. For
// an explicit override also verify the descriptor and excluded extensions.
fn policy_header_valid(tree: &TypedTree) -> bool {
    let Some(policy) = tree.get("OwnerResolvePolicy") else {
        return true;
    };
    let descriptor = match (&policy.value, policy.kind) {
        (Value::Scalar(Scalar::Byte(_)), TagKind::Byte) => "None",
        (Value::Scalar(Scalar::Enum(_)), TagKind::Byte | TagKind::Enum) => {
            "EStateRecorderOwnerResolvePolicy"
        }
        _ => return false,
    };
    header_valid(&policy.header, policy.kind)
        && read_framed_header(&policy.header, TagProfile::MemoryArchive522).is_ok_and(|header| {
            header
                .extra
                .is_some_and(|units| is_name(&units, descriptor))
        })
}

// Keep failed checks separate until resolution so each rejected actor counts
// once and the bounded diagnostics stay in source order.
#[derive(Clone, Copy)]
struct IdentityFields<'a> {
    class: Option<&'a [u16]>,
    path: Option<&'a [u16]>,
    object_name: Option<&'a [u16]>,
    guid: Option<i32>,
    policy_valid: bool,
    skip_valid: bool,
}

impl<'a> IdentityFields<'a> {
    fn exact(self) -> Option<SourceIdentity<'a>> {
        if !self.policy_valid || !self.skip_valid {
            return None;
        }
        Some(SourceIdentity {
            class: self.class?,
            path: self.path?,
            object_name: self.object_name?,
            guid: self.guid?,
        })
    }

    fn report_invalid(self, index: usize, issues: &mut IssueCollector) {
        for (field, valid) in [
            ("base.actor_class", self.class.is_some()),
            ("base.actor_path", self.path.is_some()),
            ("owner.object_name", self.object_name.is_some()),
            ("owner.guid", self.guid.is_some()),
            ("base.owner_policy", self.policy_valid),
            ("owner.skip_default", self.skip_valid),
        ] {
            if !valid {
                issues.push(
                    Some(index),
                    field,
                    ImportIssueCategory::InvalidNativeOwnerIdentity,
                );
            }
        }
    }
}

// Candidate staging has already required exact top-level uniqueness and
// zero array indices. TypedTree::get does not search nested properties.
fn owner_guid(tree: &TypedTree) -> Result<Option<i32>> {
    let Some(p) = tree.get("IcarusActorGUID") else {
        return Ok(None);
    };
    match p.value {
        Value::Scalar(Scalar::Int(id)) if header_valid(&p.header, p.kind) => {
            Ok((id > 0).then_some(id))
        }
        _ => anyhow::bail!("invalid actor GUID"),
    }
}

fn identity_fields(tree: &TypedTree) -> IdentityFields<'_> {
    let text = |field: &str, kind: TagKind| {
        let p = tree.get(field)?;
        let units = match (kind, &p.value) {
            (TagKind::Name, Value::Scalar(Scalar::Name(units)))
            | (TagKind::String, Value::Scalar(Scalar::Str(units))) => units,
            _ => return None,
        };
        (valid_identity_name(units) && header_valid(&p.header, p.kind)).then_some(units.as_slice())
    };
    IdentityFields {
        class: text(ACTOR_CLASS, TagKind::Name),
        path: text(ACTOR_PATH, TagKind::String),
        object_name: text(OBJECT_NAME, TagKind::Name),
        guid: owner_guid(tree).ok().flatten(),
        policy_valid: policy_header_valid(tree),
        skip_valid: tree.get("bSkipDefaultOwnerResolution").is_none_or(|skip| {
            matches!(skip.value, Value::Scalar(Scalar::Bool(_)))
                && header_valid(&skip.header, TagKind::Bool)
        }),
    }
}

// A record can dispute a declared target even when typed decoding could not
// prove its identity. Read its staged top-level fields directly so loss of
// typing or noncanonical string encoding cannot hide a shared key.
fn conflicting_keys<'a>(
    bytes: &[u8],
    bindings: &'a NativeOwnerBindings,
) -> Result<(Option<&'a [u16]>, Option<i32>)> {
    let profile = TagProfile::MemoryArchive522;
    let component = read_base_component_with_limit(bytes, profile, MAX_BOUNDED_COMPONENT_BYTES)?;
    let (mut path, mut guid) = (None, None);
    for field in component.fields() {
        let header = read_framed_header(field.header, profile)?;
        let enum_backed_byte = field.kind == TagKind::Byte
            && header
                .extra
                .as_deref()
                .is_some_and(|name| !is_name(name, "None"));
        let string_payload = matches!(field.kind, TagKind::Name | TagKind::String | TagKind::Enum)
            || enum_backed_byte;
        if is_name(&header.name, ACTOR_PATH)
            && string_payload
            && let Ok(frame) = read_string_frame(field.payload, ByteOrder::Little)
            && frame.consumed() == field.payload.len()
            && frame.unit_count() <= super::MAX_CATALOG_REFERENCE_UNITS
        {
            let units: Vec<_> = frame.units().collect();
            path = bindings
                .owners
                .get_key_value(&units)
                .map(|(key, _)| key.as_slice());
        } else if is_name(&header.name, "IcarusActorGUID") {
            guid = match field.kind {
                TagKind::Byte if !enum_backed_byte => field
                    .payload
                    .try_into()
                    .ok()
                    .map(|[v]: [u8; 1]| i32::from(v)),
                TagKind::Int => field.payload.try_into().ok().map(i32::from_le_bytes),
                TagKind::UInt32 => field
                    .payload
                    .try_into()
                    .ok()
                    .and_then(|b| i32::try_from(u32::from_le_bytes(b)).ok()),
                TagKind::Int64 => field
                    .payload
                    .try_into()
                    .ok()
                    .and_then(|b| i32::try_from(i64::from_le_bytes(b)).ok()),
                _ => None,
            }
            .filter(|v| *v > 0);
        }
    }
    Ok((path, guid))
}

struct OwnerClaims<'a> {
    bindings: &'a NativeOwnerBindings,
    paths: BTreeMap<&'a [u16], Option<SourceIdentity<'a>>>,
    guids: BTreeMap<i32, Option<SourceIdentity<'a>>>,
    placements: BTreeMap<&'a str, Option<SourceIdentity<'a>>>,
    actors: Vec<(&'a DecodedRecorder, Option<IdentityFields<'a>>)>,
}

impl<'a> OwnerClaims<'a> {
    fn respawn_binding(&self, actor: &DecodedRecorder) -> Result<&'a Binding> {
        let decision = actor.decision();
        ensure!(
            decision.owner_resolve_policy == OwnerResolvePolicy::RespawnOnly,
            "expected respawn-only owner policy"
        );
        ensure!(
            !decision.skip_default_owner_resolution,
            "owner skips default resolution"
        );
        ensure!(!decision.requires_stitching, "owner requires stitching");
        let i = self
            .actors
            .binary_search_by_key(&actor.source_index(), |(r, _)| r.source_index())
            .map_err(|_| anyhow::anyhow!("missing controller target recorder"))?;
        let identity = self.actors[i]
            .1
            .and_then(IdentityFields::exact)
            .context("incomplete controller target identity")?;
        self.binding(identity)
            .map_err(|issue| anyhow::anyhow!("controller target binding rejected: {issue:?}"))
    }

    fn binding(&self, identity: SourceIdentity<'_>) -> Result<&'a Binding, ImportIssueCategory> {
        use ImportIssueCategory::{
            ConflictingNativeOwnerIdentity, ConflictingNativeOwnerPlacement,
            MissingNativeOwnerBinding,
        };
        if self.paths.get(identity.path) != Some(&Some(identity))
            || self.guids.get(&identity.guid) != Some(&Some(identity))
        {
            return Err(ConflictingNativeOwnerIdentity);
        }
        let binding = self
            .bindings
            .owners
            .get(identity.path)
            .ok_or(MissingNativeOwnerBinding)?;
        if self.placements.get(binding.placement.as_str()) != Some(&Some(identity)) {
            return Err(ConflictingNativeOwnerPlacement);
        }
        Ok(binding)
    }
}

fn owner_claims<'a>(
    candidate: &'a DecodedImportCandidate,
    bindings: &'a NativeOwnerBindings,
) -> Result<OwnerClaims<'a>> {
    let (mut paths, mut guids, mut placements) =
        (BTreeMap::new(), BTreeMap::new(), BTreeMap::new());
    for (path, binding) in &bindings.owners {
        let identity = Some(SourceIdentity {
            class: &binding.class,
            path,
            object_name: &binding.object_name,
            guid: binding.guid,
        });
        claim(&mut paths, path.as_slice(), identity);
        claim(&mut guids, binding.guid, identity);
        claim(&mut placements, binding.placement.as_str(), identity);
    }
    let mut observations = Vec::new();
    for recorder in candidate
        .recorders()
        .iter()
        .filter(|r| r.decision().retained)
    {
        let actor = recorder.defaults().is_some_and(|d| d.is_actor_recorder);
        let fields = recorder
            .typing()
            .lossless()
            .map(|(component, _)| identity_fields(&component.tree));
        let identity = fields.and_then(IdentityFields::exact);
        if let Some(owner) = identity {
            claim(&mut paths, owner.path, identity);
            claim(&mut guids, owner.guid, identity);
        } else {
            let bytes = candidate
                .recorder_binary_data(recorder.source_index())
                .context("missing staged recorder")?;
            let (path, guid) = conflicting_keys(bytes, bindings)?;
            if let Some(path) = path {
                claim(&mut paths, path, None);
            }
            if let Some(guid) = guid {
                claim(&mut guids, guid, None);
            }
        }
        // Direct state recorders can also carry actor GUIDs. They participate
        // in ambiguity checks, but only actor recorders request a placement.
        if actor {
            observations.push((recorder, fields));
        }
    }

    Ok(OwnerClaims {
        bindings,
        paths,
        guids,
        placements,
        actors: observations,
    })
}

// Untyped recorders and malformed actor identities have their own diagnostics.
// Direct recorders have no placement, but a mistyped ID can still block lookup.
fn report_invalid_direct_guids(candidate: &DecodedImportCandidate, issues: &mut IssueCollector) {
    for recorder in candidate.recorders() {
        if recorder.decision().retained
            && !recorder.defaults().is_some_and(|d| d.is_actor_recorder)
            && let Some((component, _)) = recorder.typing().lossless()
            && owner_guid(&component.tree).is_err()
        {
            issues.push(
                Some(recorder.source_index()),
                "owner.guid",
                ImportIssueCategory::InvalidNativeOwnerIdentity,
            );
        }
    }
}

fn assess_controller_targets(
    candidate: &DecodedImportCandidate,
    blockers: &mut Vec<ImportBlocker>,
    issues: &mut IssueCollector,
) {
    let mut targets = None;
    let mut fields = 0;
    for recorder in candidate
        .recorders()
        .iter()
        .filter(|r| r.decision().retained && is_name(r.class_units(), super::CONTROLLER_RECORDER))
    {
        let Some((component, _)) = recorder.typing().lossless() else {
            continue;
        };
        for property in &component.tree.properties {
            let Some(field) = super::ControllerAssignment::from_name(&property.name) else {
                continue;
            };
            let Value::Scalar(Scalar::Int(uid)) = property.value else {
                continue; // The general planner reports type and decoding failures.
            };
            if uid == 0 {
                continue;
            }
            // A malformed claim anywhere prevents proving uniqueness (F-1532).
            let lookup = targets.get_or_insert_with(|| {
                controller_targets(candidate)
                    .inspect_err(|_| report_invalid_direct_guids(candidate, issues))
            });
            if lookup.as_ref().is_ok_and(|target| target(uid).is_some()) {
                continue;
            }
            fields += 1;
            issues.push(
                Some(recorder.source_index()),
                super::controller_field(field),
                ImportIssueCategory::UnresolvedControllerTarget,
            );
        }
    }
    if fields != 0 {
        blockers.push(ImportBlocker::UnresolvedControllerTargets { fields });
    }
}

pub(super) fn assess(
    candidate: &DecodedImportCandidate,
    bindings: Option<&NativeOwnerBindings>,
    catalog: Option<&CompiledNativeCatalog>,
    blockers: &mut Vec<ImportBlocker>,
    issues: &mut IssueCollector,
) -> Result<NativeOwnerTargetPlan> {
    use ImportIssueCategory::{
        InvalidNativeOwnerIdentity, UnresolvedNativeOwnerTarget, UnsupportedNativeOwnerPolicy,
    };

    let actors = || {
        candidate.recorders().iter().filter(|recorder| {
            recorder.decision().retained && recorder.defaults().is_some_and(|d| d.is_actor_recorder)
        })
    };
    let mut plan = NativeOwnerTargetPlan {
        catalog_id: catalog.map(|catalog| catalog.identity().to_owned()),
        ..NativeOwnerTargetPlan::default()
    };
    let context = match (bindings, catalog) {
        (None, _) => Err(ImportIssueCategory::MissingNativeOwnerMapBinding),
        (_, None) => Err(ImportIssueCategory::MissingNativeOwnerCatalog),
        (Some(bindings), Some(catalog)) if bindings.catalog_id != catalog.identity() => {
            Err(ImportIssueCategory::NativeOwnerCatalogMismatch)
        }
        (Some(bindings), Some(catalog)) => catalog
            .map_index(&bindings.map)
            .map(|index| (bindings, catalog, index))
            .ok_or(ImportIssueCategory::UnresolvedNativeOwnerMap),
    };
    let (bindings, catalog, map_index) = match context {
        Ok(context) => context,
        Err(category) => {
            plan.unresolved_recorders = actors().count();
            blockers.push(ImportBlocker::NativeOwnerTargetContext);
            issues.push(None, "owner.native_context", category);
            return Ok(plan);
        }
    };
    plan.native_map_index = Some(map_index);

    assess_controller_targets(candidate, blockers, issues);
    let claims = owner_claims(candidate, bindings)?;
    for (recorder, fields) in &claims.actors {
        let Some(identity) = fields.and_then(IdentityFields::exact) else {
            plan.unresolved_recorders += 1;
            if let Some(fields) = fields {
                fields.report_invalid(recorder.source_index(), issues);
            } else {
                issues.push(
                    Some(recorder.source_index()),
                    "owner.native_target",
                    InvalidNativeOwnerIdentity,
                );
            }
            continue;
        };
        let decision = recorder.decision();
        let unsupported = [
            (
                "base.owner_policy",
                !matches!(
                    decision.owner_resolve_policy,
                    OwnerResolvePolicy::FindOnly | OwnerResolvePolicy::FindOrRespawn
                ),
            ),
            ("owner.skip_default", decision.skip_default_owner_resolution),
            ("owner.requires_stitching", decision.requires_stitching),
        ];
        let resolve = || {
            let binding = claims.binding(identity)?;
            if unsupported.iter().any(|&(_, blocked)| blocked) {
                return Err(UnsupportedNativeOwnerPolicy);
            }
            let rank = catalog
                .placement_rank(&bindings.map, &binding.native_class, &binding.placement)
                .ok_or(UnresolvedNativeOwnerTarget)?;
            Ok(NativeOwnerLink {
                recorder_index: recorder.source_index(),
                owner_policy: owner_resolution(decision),
                target: NativeOwnerTarget {
                    map: bindings.map.clone(),
                    class: binding.native_class.clone(),
                    placement: binding.placement.clone(),
                    domain_id: placement_domain_id(rank),
                },
            })
        };
        match resolve() {
            Ok(link) => plan.links.push(link),
            Err(category) => {
                plan.unresolved_recorders += 1;
                let mut report =
                    |field| issues.push(Some(recorder.source_index()), field, category);
                if category == UnsupportedNativeOwnerPolicy {
                    for (field, blocked) in unsupported {
                        if blocked {
                            report(field);
                        }
                    }
                } else {
                    report("owner.native_target");
                }
            }
        }
    }
    if plan.unresolved_recorders != 0 {
        blockers.push(ImportBlocker::UnresolvedNativeOwnerTargets {
            recorders: plan.unresolved_recorders,
        });
    }
    Ok(plan)
}
