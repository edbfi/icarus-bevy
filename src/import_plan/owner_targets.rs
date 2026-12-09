//! Verify fixed native placement targets using exact source owner identities.
//! The planner never evaluates a live owner or applies recorded state.

use std::{collections::BTreeMap, fmt};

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
    import_candidate::DecodedImportCandidate,
    native_import::c001_source::header_valid,
    native_world::{
        CompiledNativeCatalog, MAX_NATIVE_PLACEMENTS, placement_domain_id, validate_key,
    },
    simulation::DomainId,
};

use super::{
    ACTOR_CLASS, ACTOR_PATH, ImportBlocker, ImportIssueCategory, IssueCollector, OBJECT_NAME,
    is_none, owner_resolution, world_catalog::reference,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct NativeMapFile {
    catalog_id: String,
    map: String,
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
}

impl NativeOwnerBindings {
    pub(super) fn compile(file: NativeMapFile) -> Result<Self> {
        ensure!(
            file.catalog_id.len() == 64
                && file
                    .catalog_id
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "native catalog identity must be lowercase SHA-256"
        );
        validate_key(&file.map)?;
        Ok(Self {
            catalog_id: file.catalog_id,
            map: file.map,
            owners: BTreeMap::new(),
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
fn policy_headers_valid(tree: &TypedTree) -> bool {
    if let Some(skip) = tree.get("bSkipDefaultOwnerResolution")
        && !(matches!(skip.value, Value::Scalar(Scalar::Bool(_)))
            && header_valid(&skip.header, TagKind::Bool))
    {
        return false;
    }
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

// Candidate staging has already required exact top-level uniqueness and
// zero array indices. TypedTree::get does not search nested properties.
fn exact_identity(tree: &TypedTree) -> Option<SourceIdentity<'_>> {
    let name = |field: &str| {
        let p = tree.get(field)?;
        match &p.value {
            Value::Scalar(Scalar::Name(units))
                if valid_identity_name(units) && header_valid(&p.header, p.kind) =>
            {
                Some(units.as_slice())
            }
            _ => None,
        }
    };
    let path = tree.get(ACTOR_PATH)?;
    let guid = tree.get("IcarusActorGUID")?;
    let Value::Scalar(Scalar::Str(units)) = &path.value else {
        return None;
    };
    let Value::Scalar(Scalar::Int(id)) = guid.value else {
        return None;
    };
    if id <= 0
        || !valid_identity_name(units)
        || !header_valid(&path.header, path.kind)
        || !header_valid(&guid.header, guid.kind)
        || !policy_headers_valid(tree)
    {
        return None;
    }
    Some(SourceIdentity {
        class: name(ACTOR_CLASS)?,
        path: units,
        object_name: name(OBJECT_NAME)?,
        guid: id,
    })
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

pub(super) fn assess(
    candidate: &DecodedImportCandidate,
    bindings: Option<&NativeOwnerBindings>,
    catalog: Option<&CompiledNativeCatalog>,
    blockers: &mut Vec<ImportBlocker>,
    issues: &mut IssueCollector,
) -> Result<NativeOwnerTargetPlan> {
    use ImportIssueCategory::{
        ConflictingNativeOwnerIdentity, ConflictingNativeOwnerPlacement,
        InvalidNativeOwnerIdentity, MissingNativeOwnerBinding, UnresolvedNativeOwnerTarget,
        UnsupportedNativeOwnerPolicy,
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
        let identity = recorder
            .typing()
            .lossless()
            .and_then(|(component, _)| exact_identity(&component.tree));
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
            observations.push((recorder, identity));
        }
    }

    for (recorder, identity) in observations {
        let resolve = || {
            let identity = identity.ok_or(InvalidNativeOwnerIdentity)?;
            if paths[identity.path].is_none() || guids[&identity.guid].is_none() {
                return Err(ConflictingNativeOwnerIdentity);
            }
            let binding = bindings
                .owners
                .get(identity.path)
                .ok_or(MissingNativeOwnerBinding)?;
            if placements[binding.placement.as_str()].is_none() {
                return Err(ConflictingNativeOwnerPlacement);
            }
            let decision = recorder.decision();
            if decision.skip_default_owner_resolution
                || decision.requires_stitching
                || !matches!(
                    decision.owner_resolve_policy,
                    OwnerResolvePolicy::FindOnly | OwnerResolvePolicy::FindOrRespawn
                )
            {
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
                issues.push(
                    Some(recorder.source_index()),
                    "owner.native_target",
                    category,
                );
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
