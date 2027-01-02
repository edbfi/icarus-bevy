use std::{
    collections::BTreeSet,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use bevy::prelude::{
    App, Component, Fixed, FixedUpdate, IntoScheduleConfigs, MinimalPlugins, Res, ResMut, Resource,
    SystemSet, Time, Virtual, World,
};
use serde::{Deserialize, Serialize};

use crate::{
    config::{PlayerBody, ServerConfig, SharedObjectBounds, SharedObjectConfig},
    metrics::LatencyHistogram,
    native_c001_inventory_owners::C001InventoryOwnerImportMetadataV1,
    native_c001_owners::C001OwnerImportMetadataV1,
    native_c001_scalar_owners::C001ScalarOwnerImportMetadataV1,
    native_import::C001InertImportMetadataV1,
    native_inventory::{
        CompiledInventoryContractsV1, InventoryContractsSnapshotV1, InventoryLiveOwnersV1,
        InventoryStateSnapshotV1, MAX_INVENTORY_GRAPH_BYTES, inventory_snapshot_allocation_bytes,
        validate_inventory_state,
    },
    native_lifecycle::{
        CompiledNativeLifecycle, LifecycleSnapshot, validate_lifecycle_relationships,
    },
    native_lifecycle_runtime::NativeLifecycleContext,
    native_relationships::{CompiledNativeRelationships, NativeRelationshipsSnapshot},
    native_runtime::{NativeRelationshipsContext, NativeWorldContext},
    native_scalar_owners::{CompiledScalarOwnerContracts, ScalarOwnerContractsSnapshotV1},
    native_world::{NativeWorldSnapshot, PreparedNativeWorld},
    preservation::PreservedSection,
};

/// Native schema without a preserved section; still written when none exists.
pub const SNAPSHOT_SCHEMA_DOMAIN: u32 = 1;
/// Native schema 1 plus exactly one verified preserved prospect section,
/// inline as Base64. Still loaded; no longer written (migrates to schema 3).
pub const SNAPSHOT_SCHEMA_PRESERVED: u32 = 2;
/// Native schema 1 plus a reference to exactly one preserved prospect section
/// held in a write-once, content-addressed sidecar file of the snapshot store.
pub const SNAPSHOT_SCHEMA_REFERENCED: u32 = 3;
/// Independently authored spatial world, embedded definitions and optional
/// opaque preserved section. The store writes any preserved section by reference.
pub const SNAPSHOT_SCHEMA_NATIVE: u32 = 4;
/// Explicit authored C001 inert-placement interpretation, with required source
/// preservation and immutable source identities. This is not official import.
pub const SNAPSHOT_SCHEMA_C001_INERT: u32 = 5;
/// Independently authored actor identities and mutable native foundation edges.
pub const SNAPSHOT_SCHEMA_RELATIONSHIPS: u32 = 6;
/// Complete declared spatial slots, with explicit live/dormant owner state and
/// transactional recorder bindings. Loading never replays a restore request.
pub const SNAPSHOT_SCHEMA_LIFECYCLE: u32 = 7;
/// Strict authored C001 owner restoration, with immutable source provenance.
pub const SNAPSHOT_SCHEMA_C001_OWNERS: u32 = 8;
/// Authored Bool/I32 owner behavior with strict source interpretation.
pub const SNAPSHOT_SCHEMA_C001_SCALAR_OWNERS: u32 = 9;
/// Authored stacked inventory, complete owner restoration and source provenance.
pub const SNAPSHOT_SCHEMA_C001_INVENTORY_OWNERS: u32 = 10;
/// Independently authored owner modifiers extending the schema-7 lifecycle.
/// This contract carries no C001 source interpretation or inventory behavior.
pub const SNAPSHOT_SCHEMA_MODIFIER_OWNERS: u32 = 11;
/// Independent authored stacked inventories with a reproducible initial recipe.
pub const SNAPSHOT_SCHEMA_INVENTORY_OWNERS: u32 = 12;
/// Retired player schema whose binding covered the release file's bytes. It
/// cannot be re-verified and refuses to open; it is never migrated.
pub const SNAPSHOT_SCHEMA_RELEASE_BOUND_PLAYERS: u32 = 13;
/// Independently authored player checkpoints in a non-preserved foundation
/// world, bound to the world and authored inputs but not to the game release.
pub const SNAPSHOT_SCHEMA_PLAYERS: u32 = 14;
/// Opt-in independently authored player inventory, fresh stores only.
pub const SNAPSHOT_SCHEMA_PLAYER_INVENTORY: u32 = 15;
pub const SNAPSHOT_SCHEMA_PLAYER_TRANSFERS: u32 = 16;
/// Transfer bags with a separately retained starting balance for every player.
pub const SNAPSHOT_SCHEMA_PLAYER_ASSIGNMENTS: u32 = 17;

/// Stable domain identity, independent of Bevy's runtime entity allocation.
#[derive(Component, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct DomainId(pub u64);

#[derive(Component, Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Position(pub [f32; 3]);

/// The server-owned identity of a live player motion entity.
///
/// This component is separate from [`DomainId`]. Live player motion is
/// session state and is not part of the persisted authored world.
#[derive(Component, Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlayerEpoch(pub u64);

/// Independent hinge direction. All storage spellings have the same size.
#[derive(Component, Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DoorState {
    Closed,
    OpenA,
    OpenB,
}

fn present_door<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<DoorState>, D::Error> {
    DoorState::deserialize(d).map(Some)
}

/// Authored foundation records, NOT the recovered ICARUS save format.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EntityRecord {
    pub id: DomainId,
    pub position: Position,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present_door"
    )]
    pub door: Option<DoorState>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WorldSnapshot {
    pub schema_version: u32,
    pub tick: u64,

    pub entities: Vec<EntityRecord>,
    /// Lossless, value-opaque supplied-save state carried unchanged between
    /// generations; required in schemas 2, 3, 5 and 8–10, optional in 4, 6, 7, 11 and 12.
    /// Shared and held compactly as its verified native encoding. Schema 5
    /// separately records its explicitly accepted authored interpretation.
    /// Serde writes the section inline under the stored `schema_version`, which is
    /// a loadable document only for schema 2; the snapshot store writes schemas
    /// 3 through 12 itself, with a sidecar reference.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "crate::preservation::snapshot_section"
    )]
    pub preserved_prospect: Option<Arc<PreservedSection>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_world: Option<NativeWorldSnapshot>,
    /// Required for schema 5, optional in schema 6; immutable source interpretation,
    /// independent of mutable native actor poses and simulation ticks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_import: Option<C001InertImportMetadataV1>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_relationships: Option<NativeRelationshipsSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_lifecycle: Option<LifecycleSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_modifiers: Option<crate::native_modifiers::ModifierWorldSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_owner_import: Option<C001OwnerImportMetadataV1>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_scalar_contracts: Option<ScalarOwnerContractsSnapshotV1>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_scalar_owner_import: Option<C001ScalarOwnerImportMetadataV1>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_inventory_contracts: Option<InventoryContractsSnapshotV1>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_inventories: Option<InventoryStateSnapshotV1>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_inventory_owner_import: Option<C001InventoryOwnerImportMetadataV1>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_inventory_authority: Option<crate::native_inventory::AuthoredInventoryAuthorityV1>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_players: Option<crate::native_players::PlayerSnapshot>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::native_player_inventory::deserialize_optional"
    )]
    pub player_inventory: Option<crate::native_player_inventory::PlayerInventorySnapshot>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WorldSnapshotFields {
    pub schema_version: u32,
    pub tick: u64,
    #[serde(deserialize_with = "crate::json::objects")]
    pub entities: Vec<EntityRecord>,
    /// Lossless, value-opaque supplied-save state carried unchanged between
    /// generations; required in schemas 2, 3, 5 and 8–10, optional in 4, 6, 7, 11 and 12.
    /// Shared and held compactly as its verified native encoding. Schema 5
    /// separately records its explicitly accepted authored interpretation.
    /// Serde writes the section inline under the stored `schema_version`, which is
    /// a loadable document only for schema 2; the snapshot store writes schemas
    /// 3 through 12 itself, with a sidecar reference.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "crate::preservation::snapshot_section"
    )]
    pub preserved_prospect: Option<Arc<PreservedSection>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_world: Option<NativeWorldSnapshot>,
    /// Required for schema 5, optional in schema 6; immutable source interpretation,
    /// independent of mutable native actor poses and simulation ticks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_import: Option<C001InertImportMetadataV1>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_relationships: Option<NativeRelationshipsSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_lifecycle: Option<LifecycleSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_modifiers: Option<crate::native_modifiers::ModifierWorldSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_owner_import: Option<C001OwnerImportMetadataV1>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_scalar_contracts: Option<ScalarOwnerContractsSnapshotV1>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_scalar_owner_import: Option<C001ScalarOwnerImportMetadataV1>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_inventory_contracts: Option<InventoryContractsSnapshotV1>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_inventories: Option<InventoryStateSnapshotV1>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_inventory_owner_import: Option<C001InventoryOwnerImportMetadataV1>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_inventory_authority: Option<crate::native_inventory::AuthoredInventoryAuthorityV1>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::native_players::deserialize_optional"
    )]
    pub native_players: Option<crate::native_players::PlayerSnapshot>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::native_player_inventory::deserialize_optional"
    )]
    pub player_inventory: Option<crate::native_player_inventory::PlayerInventorySnapshot>,
}

impl<'de> Deserialize<'de> for WorldSnapshot {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        let fields = crate::json::JsonObject::<WorldSnapshotFields>::deserialize(deserializer)
            .map_err(|_| serde::de::Error::custom("invalid native snapshot fields"))?
            .0;
        if !matches!(
            fields.schema_version,
            SNAPSHOT_SCHEMA_PLAYERS
                | SNAPSHOT_SCHEMA_PLAYER_INVENTORY
                | SNAPSHOT_SCHEMA_PLAYER_TRANSFERS
                | SNAPSHOT_SCHEMA_PLAYER_ASSIGNMENTS
        ) && (fields.native_players.is_some()
            || fields.entities.iter().any(|e| e.door.is_some()))
        {
            return Err(serde::de::Error::custom(
                "snapshot schema cannot hold player checkpoints or doors",
            ));
        }
        Ok(Self {
            schema_version: fields.schema_version,
            tick: fields.tick,
            entities: fields.entities,
            preserved_prospect: fields.preserved_prospect,
            native_world: fields.native_world,
            native_import: fields.native_import,
            native_relationships: fields.native_relationships,
            native_lifecycle: fields.native_lifecycle,
            native_modifiers: fields.native_modifiers,
            native_owner_import: fields.native_owner_import,
            native_scalar_contracts: fields.native_scalar_contracts,
            native_scalar_owner_import: fields.native_scalar_owner_import,
            native_inventory_contracts: fields.native_inventory_contracts,
            native_inventories: fields.native_inventories,
            native_inventory_owner_import: fields.native_inventory_owner_import,
            native_inventory_authority: fields.native_inventory_authority,
            native_players: fields.native_players,
            player_inventory: fields.player_inventory,
        }
        .with_stored_doors())
    }
}

impl Default for WorldSnapshot {
    fn default() -> Self {
        Self {
            schema_version: SNAPSHOT_SCHEMA_DOMAIN,
            tick: 0,
            entities: Vec::new(),
            preserved_prospect: None,
            native_world: None,
            native_import: None,
            native_relationships: None,
            native_lifecycle: None,
            native_modifiers: None,
            native_owner_import: None,
            native_scalar_contracts: None,
            native_scalar_owner_import: None,
            native_inventory_contracts: None,
            native_inventories: None,
            native_inventory_owner_import: None,
            native_inventory_authority: None,
            native_players: None,
            player_inventory: None,
        }
    }
}

impl WorldSnapshot {
    /// Keep offline edits bound to exactly the door IDs present on disk.
    /// Startup checks the declaration independently before replacing this
    /// context with the one prepared from the operator's configuration.
    pub(crate) fn with_stored_doors(mut self) -> Self {
        if let Some(players) = &mut self.native_players {
            let mut ids: Vec<_> = self
                .entities
                .iter()
                .filter_map(|record| record.door.map(|_| record.id.0))
                .collect();
            if !ids.is_empty() {
                ids.sort_unstable();
                players.context.requires_shared_objects = true;
                players.context.door_ids = ids.into();
            }
        }
        self
    }

    pub fn validate(&self) -> Result<()> {
        self.validate_with_unpositioned_doors(&[])
    }

    // Only live capture can see doors that have their state but no position.
    // They count for membership, never as serializable records.
    fn validate_with_unpositioned_doors(&self, unpositioned: &[DomainId]) -> Result<()> {
        if matches!(
            self.schema_version,
            SNAPSHOT_SCHEMA_PLAYERS
                | SNAPSHOT_SCHEMA_PLAYER_INVENTORY
                | SNAPSHOT_SCHEMA_PLAYER_TRANSFERS
                | SNAPSHOT_SCHEMA_PLAYER_ASSIGNMENTS
        ) {
            match (&self.player_inventory, self.schema_version) {
                (Some(inventory), schema) if inventory.mode().snapshot_schema() == schema => {
                    inventory.validate(
                        self.native_players
                            .as_ref()
                            .context("player inventory requires players")?,
                    )?
                }
                (None, SNAPSHOT_SCHEMA_PLAYERS) => (),
                _ => anyhow::bail!("player inventory schema mismatch"),
            }
            let players = self
                .native_players
                .as_ref()
                .context("the player schema requires player checkpoints")?;
            players.validate()?;
            ensure!(
                self.preserved_prospect.is_none()
                    && self.native_world.is_none()
                    && self.native_import.is_none()
                    && self.native_relationships.is_none()
                    && self.native_lifecycle.is_none()
                    && self.native_modifiers.is_none()
                    && self.native_owner_import.is_none()
                    && self.native_scalar_contracts.is_none()
                    && self.native_scalar_owner_import.is_none()
                    && self.native_inventory_contracts.is_none()
                    && self.native_inventories.is_none()
                    && self.native_inventory_owner_import.is_none()
                    && self.native_inventory_authority.is_none(),
                "the player schema supports only foundation state"
            );
            let mut ids = BTreeSet::new();
            for entity in &self.entities {
                ensure!(
                    entity.id.0 != 0
                        && ids.insert(entity.id)
                        && entity.position.0.iter().all(|v| v.is_finite()),
                    "invalid foundation record"
                );
            }
            validate_door_membership(&self.entities, unpositioned, &players.context().door_ids)?;
            return Ok(());
        }
        ensure!(
            unpositioned.is_empty() && self.entities.iter().all(|record| record.door.is_none()),
            "door state requires a player snapshot"
        );
        ensure!(
            self.native_players.is_none() && self.player_inventory.is_none(),
            "snapshot schema cannot hold player checkpoints"
        );
        if self.schema_version != SNAPSHOT_SCHEMA_INVENTORY_OWNERS {
            ensure!(
                self.native_inventory_authority.is_none(),
                "this snapshot schema cannot hold authored inventory authority"
            );
        }
        if self.schema_version != SNAPSHOT_SCHEMA_MODIFIER_OWNERS {
            ensure!(
                self.native_modifiers.is_none(),
                "this snapshot schema cannot hold modifier owner state"
            );
        } else {
            self.native_modifiers
                .as_ref()
                .context("schema 11 requires modifier owner state")?;
        }
        if !matches!(
            self.schema_version,
            SNAPSHOT_SCHEMA_C001_INVENTORY_OWNERS | SNAPSHOT_SCHEMA_INVENTORY_OWNERS
        ) {
            ensure!(
                self.native_inventory_contracts.is_none()
                    && self.native_inventories.is_none()
                    && self.native_inventory_owner_import.is_none(),
                "this snapshot schema cannot hold inventory owner state"
            );
        } else if self.schema_version == SNAPSHOT_SCHEMA_C001_INVENTORY_OWNERS {
            let bytes = inventory_snapshot_allocation_bytes(
                self.native_inventory_contracts
                    .as_ref()
                    .context("schema 10 requires inventory contracts")?,
                self.native_inventories
                    .as_ref()
                    .context("schema 10 requires inventory state")?,
            )?
            .checked_add(
                self.native_inventory_owner_import
                    .as_ref()
                    .context("schema 10 requires inventory provenance")?
                    .allocation_bytes()?,
            )
            .context("inventory snapshot allocation limit")?;
            ensure!(
                bytes <= MAX_INVENTORY_GRAPH_BYTES,
                "inventory snapshot allocation limit"
            );
        }
        if !matches!(
            self.schema_version,
            SNAPSHOT_SCHEMA_C001_SCALAR_OWNERS | SNAPSHOT_SCHEMA_C001_INVENTORY_OWNERS
        ) {
            ensure!(
                self.native_scalar_contracts.is_none() && self.native_scalar_owner_import.is_none(),
                "this snapshot schema cannot hold scalar owner state"
            );
        }
        if matches!(
            self.schema_version,
            SNAPSHOT_SCHEMA_LIFECYCLE
                | SNAPSHOT_SCHEMA_C001_OWNERS
                | SNAPSHOT_SCHEMA_C001_SCALAR_OWNERS
                | SNAPSHOT_SCHEMA_C001_INVENTORY_OWNERS
                | SNAPSHOT_SCHEMA_MODIFIER_OWNERS
                | SNAPSHOT_SCHEMA_INVENTORY_OWNERS
        ) {
            ensure!(
                self.entities.is_empty(),
                "lifecycle schema cannot hold foundation entities"
            );
            ensure!(
                self.native_import.is_none(),
                "lifecycle schema cannot hold inert import metadata"
            );
            let native = self
                .native_world
                .as_ref()
                .context("lifecycle schema requires spatial slots")?;
            let lifecycle = self
                .native_lifecycle
                .as_ref()
                .context("lifecycle schema requires lifecycle state")?;
            CompiledNativeLifecycle::from_snapshot(lifecycle, native)?;
            validate_lifecycle_relationships(
                native,
                lifecycle,
                self.native_relationships.as_ref(),
            )?;
            if let Some(modifiers) = &self.native_modifiers {
                modifiers.validate(lifecycle)?;
            }
            if self.schema_version == SNAPSHOT_SCHEMA_INVENTORY_OWNERS {
                ensure!(
                    self.native_inventory_owner_import.is_none()
                        && self.native_owner_import.is_none()
                        && self.native_scalar_owner_import.is_none(),
                    "authored inventory cannot hold source provenance"
                );
                let declarations = self
                    .native_inventory_contracts
                    .as_ref()
                    .context("schema 12 requires inventory contracts")?;
                let state = self
                    .native_inventories
                    .as_ref()
                    .context("schema 12 requires inventory state")?;
                let authority = self
                    .native_inventory_authority
                    .as_ref()
                    .context("schema 12 requires inventory authority")?;
                let catalog = crate::native_world::CompiledNativeCatalog::compile(
                    native.definitions.clone(),
                )?;
                let compiled = CompiledInventoryContractsV1::from_snapshot(declarations, &catalog)?;
                authority.validate(&compiled, declarations, lifecycle, state)?;
            }
            if self.schema_version == SNAPSHOT_SCHEMA_C001_INVENTORY_OWNERS {
                ensure!(
                    self.native_owner_import.is_none() && self.native_scalar_owner_import.is_none(),
                    "schema 10 cannot hold older owner provenance"
                );
                let scalar = self
                    .native_scalar_contracts
                    .as_ref()
                    .context("schema 10 requires scalar contracts")?;
                CompiledScalarOwnerContracts::from_snapshot(scalar, native)?
                    .validate_native(native)?;
                let contracts = self
                    .native_inventory_contracts
                    .as_ref()
                    .context("schema 10 requires inventory contracts")?;
                let state = self
                    .native_inventories
                    .as_ref()
                    .context("schema 10 requires inventory state")?;
                let metadata = self
                    .native_inventory_owner_import
                    .as_ref()
                    .context("schema 10 requires inventory provenance")?;
                let catalog = crate::native_world::CompiledNativeCatalog::compile(
                    native.definitions.clone(),
                )?;
                let compiled = CompiledInventoryContractsV1::from_snapshot(contracts, &catalog)?;
                let live = InventoryLiveOwnersV1 {
                    owners: lifecycle
                        .slots
                        .iter()
                        .filter(|s| s.presence == crate::native_lifecycle::Presence::Live)
                        .map(|s| crate::native_lifecycle::OwnerHandle {
                            id: s.id,
                            incarnation: s.incarnation,
                        })
                        .collect(),
                };
                validate_inventory_state(
                    &compiled,
                    state,
                    &metadata.inventory_initial.initial_totals,
                    &live,
                )?;
                metadata.validate(
                    native,
                    lifecycle,
                    scalar,
                    contracts,
                    state,
                    self.preserved_prospect
                        .as_deref()
                        .context("schema 10 requires its preserved source")?,
                )?;
            } else if self.schema_version == SNAPSHOT_SCHEMA_C001_SCALAR_OWNERS {
                ensure!(
                    self.native_owner_import.is_none(),
                    "schema 9 cannot hold owner import metadata"
                );
                let contracts = self
                    .native_scalar_contracts
                    .as_ref()
                    .context("schema 9 requires scalar contracts")?;
                CompiledScalarOwnerContracts::from_snapshot(contracts, native)?
                    .validate_native(native)?;
                self.native_scalar_owner_import
                    .as_ref()
                    .context("schema 9 requires scalar import metadata")?
                    .validate(
                        native,
                        lifecycle,
                        contracts,
                        self.preserved_prospect
                            .as_deref()
                            .context("schema 9 requires its preserved source")?,
                    )?;
            } else if self.schema_version == SNAPSHOT_SCHEMA_C001_OWNERS {
                self.native_owner_import
                    .as_ref()
                    .context("schema 8 requires owner import metadata")?
                    .validate(
                        native,
                        lifecycle,
                        self.preserved_prospect
                            .as_deref()
                            .context("schema 8 requires its preserved source")?,
                    )?;
            } else {
                ensure!(
                    self.native_owner_import.is_none(),
                    "schema {} cannot hold owner import metadata",
                    self.schema_version
                );
            }
            return Ok(());
        }
        ensure!(
            self.native_owner_import.is_none(),
            "this snapshot schema cannot hold owner import metadata"
        );
        ensure!(
            self.native_lifecycle.is_none(),
            "this snapshot schema cannot hold lifecycle state"
        );
        if self.schema_version == SNAPSHOT_SCHEMA_RELATIONSHIPS {
            ensure!(
                self.entities.is_empty(),
                "schema 6 cannot hold foundation entities"
            );
            let native = self
                .native_world
                .as_ref()
                .context("schema 6 requires native world records")?;
            native.validate()?;
            CompiledNativeRelationships::from_snapshot(
                self.native_relationships
                    .as_ref()
                    .context("schema 6 requires relationship state")?,
                native,
            )?;
            if let Some(metadata) = &self.native_import {
                metadata.validate(
                    native,
                    self.preserved_prospect
                        .as_deref()
                        .context("import metadata requires its preserved source")?,
                )?;
            }
            return Ok(());
        }
        ensure!(
            self.native_relationships.is_none(),
            "this snapshot schema cannot hold relationships"
        );
        if self.schema_version == SNAPSHOT_SCHEMA_C001_INERT {
            ensure!(
                self.entities.is_empty(),
                "schema 5 cannot hold foundation entities"
            );
            let native = self
                .native_world
                .as_ref()
                .context("schema 5 requires native world records")?;
            native.validate()?;
            return self
                .native_import
                .as_ref()
                .context("schema 5 requires import metadata")?
                .validate(
                    native,
                    self.preserved_prospect
                        .as_deref()
                        .context("schema 5 requires its preserved source")?,
                );
        }
        ensure!(
            self.native_import.is_none(),
            "this snapshot schema cannot hold import metadata"
        );
        if self.schema_version == SNAPSHOT_SCHEMA_NATIVE {
            ensure!(
                self.entities.is_empty(),
                "schema 4 cannot hold foundation entities"
            );
            return self
                .native_world
                .as_ref()
                .context("schema 4 requires native world records")?
                .validate();
        }
        ensure!(
            self.native_world.is_none(),
            "legacy schema cannot hold native world records"
        );
        match (self.schema_version, &self.preserved_prospect) {
            (SNAPSHOT_SCHEMA_DOMAIN, None)
            | (SNAPSHOT_SCHEMA_PRESERVED | SNAPSHOT_SCHEMA_REFERENCED, Some(_)) => {}
            (SNAPSHOT_SCHEMA_DOMAIN, Some(_)) => {
                bail!("native snapshot schema 1 cannot hold a preserved section")
            }
            (schema @ (SNAPSHOT_SCHEMA_PRESERVED | SNAPSHOT_SCHEMA_REFERENCED), None) => {
                bail!("native snapshot schema {schema} requires its preserved section")
            }
            (other, _) => bail!("unsupported native snapshot schema {other}"),
        }
        let mut ids = BTreeSet::new();
        for entity in &self.entities {
            ensure!(
                entity.id.0 != 0 && ids.insert(entity.id),
                "invalid or duplicate domain ID {}",
                entity.id.0
            );
            ensure!(
                entity
                    .position
                    .0
                    .iter()
                    .all(|coordinate| coordinate.is_finite()),
                "nonfinite position for {}",
                entity.id.0
            );
        }
        Ok(())
    }
}

impl PreparedNativeWorld {
    /// A complete authored world at tick zero; this performs no I/O or import.
    pub fn initial_snapshot(&self) -> WorldSnapshot {
        WorldSnapshot {
            schema_version: SNAPSHOT_SCHEMA_NATIVE,
            native_world: Some(self.snapshot().clone()),
            ..Default::default()
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct PlayerInventoryBinding {
    pub recipe_id: String,
    pub mode: crate::native_player_inventory::PlayerInventoryMode,
    pub declaration: [u8; 32],
}
/// Required capture contract, installed only by `build_app`. Losing it is an
/// incomplete world, never a reason to select a smaller persistence schema.
#[derive(Resource, Clone)]
pub struct SnapshotMode {
    native: bool,
    shared_objects: Arc<[SharedObjectConfig]>,
    shared_object_bounds: Arc<[SharedObjectBounds]>,
    player_body: Option<PlayerBody>,
    spawn_points: Arc<[crate::spawn_placement::SpawnPoint]>,
    players: Option<crate::native_players::PlayerContext>,
    player_inventory: Option<PlayerInventoryBinding>,
    player_inventory_activation: Option<Arc<()>>,
    native_activation: Option<NativeWorldContext>,
    relationship_activation: Option<NativeRelationshipsContext>,
    lifecycle_activation: Option<NativeLifecycleContext>,
    preserved: Option<Arc<PreservedSection>>,
    imported: Option<Arc<C001InertImportMetadataV1>>,
}

#[derive(Clone, Copy)]
pub(crate) struct SharedObjectLayout<'a> {
    pub objects: &'a [SharedObjectConfig],
    pub bounds: &'a [SharedObjectBounds],
    pub body: Option<PlayerBody>,
}

pub(crate) fn shared_object_declaration(world: &World) -> Option<SharedObjectLayout<'_>> {
    let mode = world.get_resource::<SnapshotMode>()?;
    Some(SharedObjectLayout {
        objects: &mode.shared_objects,
        bounds: &mode.shared_object_bounds,
        body: mode.player_body,
    })
}

pub(crate) fn check_shared_declaration(
    world: &World,
    network: &crate::config::NetworkConfig,
) -> Result<()> {
    let mode = world.get_resource::<SnapshotMode>();
    ensure!(
        network.player_body == mode.and_then(|m| m.player_body),
        "network.player_body differs from capture configuration"
    );
    if !network.shared_object_bounds.is_empty() {
        ensure!(
            network.spawn.points == mode.map_or(&[][..], |m| m.spawn_points.as_ref()),
            "network.spawn differs from capture configuration"
        );
    }
    ensure!(
        network.shared_objects == mode.map_or(&[][..], |m| m.shared_objects.as_ref())
            && network.shared_object_bounds
                == mode.map_or(&[][..], |m| m.shared_object_bounds.as_ref()),
        "shared objects or bounds differ from capture configuration"
    );
    Ok(())
}

pub(crate) fn lifecycle_activation(world: &World) -> Result<Option<&NativeLifecycleContext>> {
    Ok(world
        .get_resource::<SnapshotMode>()
        .context("world lacks required snapshot mode")?
        .lifecycle_activation
        .as_ref())
}

/// Validate private activation pins before any native query, edit or capture.
pub(crate) fn validate_native_activation(
    world: &World,
    context: &NativeWorldContext,
) -> Result<()> {
    crate::native_lifecycle_runtime::ensure_no_lifecycle_state(world)?;
    let mode = world
        .get_resource::<SnapshotMode>()
        .context("world lacks required snapshot mode")?;
    ensure!(
        mode.native
            && mode
                .native_activation
                .as_ref()
                .is_some_and(|expected| expected.same_activation(context)),
        "world native context differs from its loaded activation"
    );
    ensure!(
        match (
            world.get_resource::<NativeRelationshipsContext>(),
            &mode.relationship_activation
        ) {
            (None, None) => true,
            (Some(actual), Some(expected)) => actual.same_activation(expected),
            _ => false,
        },
        "world relationship context differs from its loaded activation"
    );
    Ok(())
}

/// Pin the lifecycle mode independently of its mutable entity registry. A
/// replacement updates that registry, but cannot replace the loaded contract.
pub(crate) fn validate_lifecycle_activation(
    world: &World,
    context: &NativeLifecycleContext,
) -> Result<()> {
    let mode = world
        .get_resource::<SnapshotMode>()
        .context("world lacks required snapshot mode")?;
    ensure!(
        mode.lifecycle_activation
            .as_ref()
            .is_some_and(|expected| expected.same_activation(context)),
        "world lifecycle context differs from its loaded activation"
    );
    ensure!(
        mode.native_activation.is_none()
            && mode.relationship_activation.is_none()
            && mode.imported.is_none(),
        "lifecycle world contains an incompatible capture contract"
    );
    ensure!(
        world.contains_resource::<SimulationClock>(),
        "world lacks required simulation clock"
    );
    ensure!(
        !world.contains_resource::<C001InertImportState>(),
        "lifecycle world contains source import metadata"
    );
    let actual = world
        .get_resource::<PreservedProspectState>()
        .map(|state| &state.0);
    ensure!(
        match (actual, &mode.preserved) {
            (None, None) => true,
            (Some(actual), Some(expected)) =>
                Arc::ptr_eq(actual, expected)
                    || actual.encoded_sha256() == expected.encoded_sha256(),
            _ => false,
        },
        "world preserved section differs from its loaded capture contract"
    );
    Ok(())
}

/// The loaded preserved section, handed back unchanged to every capture.
#[derive(Resource, Clone)]
pub struct PreservedProspectState(pub Arc<PreservedSection>);

/// Immutable source interpretation retained through native edits and saves.
/// Capture checks it against the privately pinned loaded contract; losing it or
/// replacing it with different metadata cannot downgrade the persistence mode.
#[derive(Resource, Clone)]
pub struct C001InertImportState(pub Arc<C001InertImportMetadataV1>);

#[derive(Resource, Default)]
pub struct SimulationClock {
    pub tick: u64,
}

/// Elapsed time on a run's clock: wall time, or exact simulated time when
/// compressed (the truncated tick interval would drift).
#[derive(Clone, Copy, Debug)]
pub struct RunClock {
    pub compressed: bool,
    pub start: Instant,
    pub start_tick: u64,
    pub tick_hz: u32,
}

impl RunClock {
    /// `tick` must not precede `start_tick`; simulation ticks only increase.
    #[must_use]
    pub fn elapsed(&self, tick: u64) -> Duration {
        if self.compressed {
            let nanos =
                u128::from(tick - self.start_tick) * 1_000_000_000 / u128::from(self.tick_hz);
            Duration::from_nanos(u64::try_from(nanos).unwrap_or(u64::MAX))
        } else {
            self.start.elapsed()
        }
    }
}

/// Tick-duration histogram range: 1 µs buckets up to 131,072 µs (1 MiB).
pub const TICK_HISTOGRAM_BUCKETS: usize = 131_072;

#[derive(Resource)]
pub struct TickMetrics {
    pub deadline_misses: u64,
    pub last_tick_micros: u64,
    pub max_tick_micros: u64,
    /// Every completed tick's duration since start, in fixed memory.
    pub tick_micros: LatencyHistogram,
    started: Option<Instant>,
}

impl Default for TickMetrics {
    fn default() -> Self {
        Self {
            deadline_misses: 0,
            last_tick_micros: 0,
            max_tick_micros: 0,
            tick_micros: LatencyHistogram::new(1, TICK_HISTOGRAM_BUCKETS),
            started: None,
        }
    }
}

/// Opt-in `[network] pause_when_empty` state, present only with that option.
/// Native policy modelled on other builds' empty prospect clocks (F-1271,
/// F-895), carried from their scope and not claimed for the pinned release.
/// Refreshed each update after the network poll and before the fixed loop,
/// so a join unpauses that update and the last close pauses within one.
#[derive(Resource, Debug)]
pub struct WorldOccupancy {
    joined: usize,
    paused_since: Option<Instant>,
    paused_total: Duration,
    pauses: u64,
}

impl WorldOccupancy {
    /// Empty and paused: no session is joined before the first poll.
    #[must_use]
    pub fn new(now: Instant) -> Self {
        Self {
            joined: 0,
            paused_since: Some(now),
            paused_total: Duration::ZERO,
            pauses: 1,
        }
    }

    pub fn refresh(&mut self, joined: usize, now: Instant) {
        self.joined = joined;
        match (joined == 0, self.paused_since) {
            (true, None) => {
                self.paused_since = Some(now);
                self.pauses = self.pauses.saturating_add(1);
            }
            (false, Some(since)) => {
                self.paused_total = self
                    .paused_total
                    .saturating_add(now.saturating_duration_since(since));
                self.paused_since = None;
            }
            _ => {}
        }
    }

    #[must_use]
    pub fn paused(&self) -> bool {
        self.paused_since.is_some()
    }

    /// Real time spent paused since start, including the current pause.
    #[must_use]
    pub fn paused_for(&self, now: Instant) -> Duration {
        self.paused_total.saturating_add(
            self.paused_since
                .map_or(Duration::ZERO, |since| now.saturating_duration_since(since)),
        )
    }

    /// Run-record fields: joined sessions at the last refresh, pause state,
    /// whole paused milliseconds and how many pauses began (start included).
    #[must_use]
    pub fn record(&self, now: Instant) -> serde_json::Value {
        serde_json::json!({
            "paused": self.paused(),
            "joined": self.joined,
            "paused_ms": u64::try_from(self.paused_for(now).as_millis()).unwrap_or(u64::MAX),
            "pauses": self.pauses,
        })
    }
}

/// Run condition of tick work: true unless `pause_when_empty` holds the world.
#[must_use]
pub fn world_running(occupancy: Option<Res<WorldOccupancy>>) -> bool {
    occupancy.is_none_or(|occupancy| !occupancy.paused())
}

fn refresh_world_occupancy(world: &mut World) {
    let joined = world
        .get_resource::<crate::experimental::peer_lab::PeerLab>()
        .map_or(0, crate::experimental::peer_lab::PeerLab::joined_count);
    if let Some(mut occupancy) = world.get_resource_mut::<WorldOccupancy>() {
        occupancy.refresh(joined, Instant::now());
    }
}

#[derive(SystemSet, Debug, Hash, PartialEq, Eq, Clone)]
pub enum SimulationSet {
    Begin,
    Input,
    Gameplay,
    Finish,
}

pub fn build_app(config: &ServerConfig, snapshot: &WorldSnapshot) -> Result<App> {
    config.validate()?;
    snapshot.validate()?;
    if config.network.authored_controller_leave && snapshot.player_inventory.is_some() {
        crate::persistence::SnapshotStore::preflight_leave_startup(snapshot)?;
    }
    crate::network::shared_objects::validate_context(
        snapshot
            .native_players
            .as_ref()
            .map(|players| players.context()),
        &config.network,
    )?;
    let imported = snapshot
        .native_import
        .as_ref()
        .map(|metadata| Arc::new(metadata.clone()));
    let mut app = App::new();
    app.add_plugins(MinimalPlugins)
        .insert_resource(Time::<Fixed>::from_duration(config.tick_interval()))
        .insert_resource(SimulationClock {
            tick: snapshot.tick,
        })
        .insert_resource(SnapshotMode {
            native: snapshot.native_world.is_some(),
            shared_objects: config.network.shared_objects.clone().into(),
            shared_object_bounds: config.network.shared_object_bounds.clone().into(),
            player_body: config.network.player_body,
            spawn_points: config.network.spawn.points.as_slice().into(),
            players: snapshot
                .native_players
                .as_ref()
                .map(|p| p.context().clone()),
            player_inventory: snapshot
                .player_inventory
                .as_ref()
                .map(|i| PlayerInventoryBinding {
                    recipe_id: i.recipe_id().to_owned(),
                    mode: i.mode(),
                    declaration: snapshot
                        .native_players
                        .as_ref()
                        .expect("validated players")
                        .context()
                        .declaration_digest(),
                }),
            player_inventory_activation: None,
            native_activation: None,
            relationship_activation: None,
            lifecycle_activation: None,
            preserved: snapshot.preserved_prospect.clone(),
            imported: imported.clone(),
        })
        .init_resource::<TickMetrics>()
        .configure_sets(
            FixedUpdate,
            (
                SimulationSet::Begin.run_if(world_running),
                SimulationSet::Input.run_if(world_running),
                SimulationSet::Gameplay.run_if(world_running),
                SimulationSet::Finish.run_if(world_running),
            )
                .chain(),
        )
        .add_systems(FixedUpdate, begin_tick.in_set(SimulationSet::Begin))
        .add_systems(
            FixedUpdate,
            finish_tick
                .in_set(SimulationSet::Finish)
                .run_if(crate::native_player_runtime::consumption_can_finish)
                .run_if(crate::network::authored_clock_can_finish),
        );
    app.world_mut()
        .resource_mut::<Time<Virtual>>()
        .set_max_delta(config.tick_interval() * config.max_catch_up_ticks);
    if config.network.pause_when_empty {
        use bevy::app::{RunFixedMainLoop, RunFixedMainLoopSystems};
        app.insert_resource(WorldOccupancy::new(Instant::now()))
            .add_systems(
                RunFixedMainLoop,
                refresh_world_occupancy
                    .in_set(RunFixedMainLoopSystems::BeforeFixedMainLoop)
                    .after(crate::experimental::peer_lab::poll_peer_lab),
            );
    }
    if let Some(players) = &snapshot.native_players {
        app.insert_resource(
            crate::native_player_runtime::PlayerRegistry::new_with_inventory(
                players.clone(),
                players.context(),
                64,
                snapshot.player_inventory.clone(),
            )?,
        );
    }
    let authored_clock = config
        .network
        .authored_world
        .as_ref()
        .and_then(|world| world.clock.as_ref());
    ensure!(
        authored_clock.is_none() || snapshot.native_players.is_some(),
        "authored clock requires schema 14"
    );
    crate::network::install_authored_clock_runtime(&mut app, authored_clock, config.tick_hz)?;
    ensure!(
        config.network.player_depletion_damage.is_none()
            || config.network.player_consumption.is_some(),
        "player depletion damage requires player consumption"
    );
    if let Some(consumption) = config.network.player_consumption {
        consumption.validate()?;
        ensure!(
            snapshot.native_players.is_some(),
            "player consumption requires schema 14"
        );
        if let Some(damage) = config.network.player_depletion_damage {
            crate::native_player_runtime::install_survival(
                &mut app,
                consumption,
                Some(damage),
                config.tick_hz,
            )?;
        } else {
            crate::native_player_runtime::install_consumption(
                &mut app,
                consumption,
                config.tick_hz,
            )?;
        }
    }
    for entity in &snapshot.entities {
        let mut live = app.world_mut().spawn((entity.id, entity.position));
        if let Some(state) = entity.door {
            live.insert(state);
        }
    }
    if !config.network.shared_objects.is_empty() {
        crate::network::shared_objects::resolve(app.world_mut(), &config.network)?;
    }
    if matches!(
        snapshot.schema_version,
        SNAPSHOT_SCHEMA_LIFECYCLE
            | SNAPSHOT_SCHEMA_C001_OWNERS
            | SNAPSHOT_SCHEMA_C001_SCALAR_OWNERS
            | SNAPSHOT_SCHEMA_C001_INVENTORY_OWNERS
            | SNAPSHOT_SCHEMA_MODIFIER_OWNERS
            | SNAPSHOT_SCHEMA_INVENTORY_OWNERS
    ) {
        crate::native_lifecycle_runtime::activate_lifecycle(app.world_mut(), snapshot)?;
    } else if let Some(native) = &snapshot.native_world {
        crate::native_runtime::activate(app.world_mut(), native)?;
        if let Some(relationships) = &snapshot.native_relationships {
            crate::native_runtime::activate_relationships(app.world_mut(), native, relationships)?;
        }
    }
    if snapshot.schema_version == SNAPSHOT_SCHEMA_MODIFIER_OWNERS {
        let activation = app.world().resource::<NativeLifecycleContext>().clone();
        let mut clock =
            crate::native_lifecycle_runtime::ModifierTickClock::new(config, snapshot.tick);
        app.add_systems(
            FixedUpdate,
            (move |world: &mut World| {
                crate::native_lifecycle_runtime::tick_native_modifiers(
                    world,
                    &activation,
                    &mut clock,
                )
            })
            .after(SimulationSet::Input)
            .before(SimulationSet::Gameplay)
            .run_if(world_running),
        );
    }
    if let Some(preserved) = &snapshot.preserved_prospect {
        app.insert_resource(PreservedProspectState(Arc::clone(preserved)));
    }
    if let Some(imported) = imported {
        app.insert_resource(C001InertImportState(imported));
    }
    let native_activation = app.world().get_resource::<NativeWorldContext>().cloned();
    let relationship_activation = app
        .world()
        .get_resource::<NativeRelationshipsContext>()
        .cloned();
    let lifecycle_activation = app
        .world()
        .get_resource::<NativeLifecycleContext>()
        .cloned();
    let player_inventory_activation = app
        .world()
        .get_resource::<crate::native_player_runtime::PlayerRegistry>()
        .and_then(|r| r.inventory_capture_identity());
    let mut mode = app.world_mut().resource_mut::<SnapshotMode>();
    mode.player_inventory_activation = player_inventory_activation;
    mode.native_activation = native_activation;
    mode.relationship_activation = relationship_activation;
    mode.lifecycle_activation = lifecycle_activation;
    Ok(app)
}

#[derive(Resource)]
struct AuthoredPreloopGuard;

/// Enabled survival features validate before TimePlugin's First-system and
/// fixed-loop driver read Time<Fixed>. Omitted features never install this guard.
pub(crate) fn install_authored_preloop_guard(app: &mut App) {
    use bevy::{
        app::{RunFixedMainLoop, RunFixedMainLoopSystems},
        prelude::First,
        time::TimeSystems,
    };
    if app.world().contains_resource::<AuthoredPreloopGuard>() {
        return;
    }
    app.insert_resource(AuthoredPreloopGuard)
        .add_systems(First, reconcile_authored_preloop.before(TimeSystems))
        .configure_sets(
            First,
            TimeSystems
                .run_if(crate::native_player_runtime::consumption_can_finish)
                .run_if(crate::network::authored_clock_can_finish),
        )
        .add_systems(
            RunFixedMainLoop,
            reconcile_authored_preloop
                .before(RunFixedMainLoopSystems::BeforeFixedMainLoop)
                .before(RunFixedMainLoopSystems::FixedMainLoop),
        )
        .configure_sets(
            RunFixedMainLoop,
            RunFixedMainLoopSystems::FixedMainLoop
                .run_if(crate::native_player_runtime::consumption_can_finish)
                .run_if(crate::network::authored_clock_can_finish),
        );
}

fn reconcile_authored_preloop(world: &mut World) {
    // Evaluate both checks: either feature may have lost an owner. Each check
    // latches its own failure before Bevy or network publication can proceed.
    let _ = crate::native_player_runtime::reconcile_consumption_runtime(world);
    let _ = crate::network::reconcile_authored_clock(world);
}

fn begin_tick(mut metrics: ResMut<TickMetrics>) {
    metrics.started = Some(Instant::now());
}

fn finish_tick(
    mut clock: ResMut<SimulationClock>,
    mut metrics: ResMut<TickMetrics>,
    time: Res<Time<Fixed>>,
) {
    clock.tick = clock.tick.saturating_add(1);
    if let Some(started) = metrics.started.take() {
        let elapsed = started.elapsed();
        metrics.last_tick_micros = elapsed.as_micros().min(u128::from(u64::MAX)) as u64;
        metrics.max_tick_micros = metrics.max_tick_micros.max(metrics.last_tick_micros);
        let last = metrics.last_tick_micros;
        metrics.tick_micros.record(last);
        if elapsed > time.timestep() {
            metrics.deadline_misses += 1;
        }
    }
}

#[derive(Debug)]
pub(crate) struct IncompleteDomainEntity {
    id: u64,
}

impl std::fmt::Display for IncompleteDomainEntity {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "domain entity {} lacks required Position",
            self.id
        )
    }
}

impl std::error::Error for IncompleteDomainEntity {}

fn invalid_incomplete_domain_id(id: DomainId) -> anyhow::Error {
    anyhow::anyhow!(
        "domain entity {} lacks required Position and has an invalid or duplicate domain ID",
        id.0
    )
}

pub fn capture(world: &mut World) -> Result<WorldSnapshot> {
    crate::network::authored_clock_runtime_health(world)?;
    crate::native_player_runtime::consumption_runtime_health(world)?;
    let tick = world
        .get_resource::<SimulationClock>()
        .context("world lacks required simulation clock")?
        .tick;
    // Borrow the immutable capture contract; cloning it also copies the pinned
    // actor registries and relationship identities on every autosave.
    let mode = world
        .get_resource::<SnapshotMode>()
        .context("world lacks required snapshot mode")?;
    ensure!(
        mode.players.is_some()
            == world.contains_resource::<crate::native_player_runtime::PlayerRegistry>(),
        "player checkpoint resource differs from activation"
    );
    let preserved_prospect = world
        .get_resource::<PreservedProspectState>()
        .map(|state| Arc::clone(&state.0));
    let same_preserved = match (&preserved_prospect, &mode.preserved) {
        (None, None) => true,
        (Some(actual), Some(expected)) => {
            Arc::ptr_eq(actual, expected) || actual.encoded_sha256() == expected.encoded_sha256()
        }
        _ => false,
    };
    ensure!(
        same_preserved,
        "world preserved section differs from its loaded capture contract"
    );
    let actual_import = world
        .get_resource::<C001InertImportState>()
        .map(|state| &state.0);
    ensure!(
        match (actual_import, &mode.imported) {
            (None, None) => true,
            (Some(actual), Some(expected)) => Arc::ptr_eq(actual, expected) || actual == expected,
            _ => false,
        },
        "world import metadata differs from its loaded capture contract"
    );
    if mode.lifecycle_activation.is_some() {
        return crate::native_lifecycle_runtime::capture_lifecycle(world);
    }
    crate::native_lifecycle_runtime::ensure_no_lifecycle_state(world)?;
    if mode.native {
        let (native, relationships) = crate::native_runtime::capture_native(world)?;
        if let Some(metadata) = &mode.imported {
            ensure!(
                native.catalog_id == metadata.native_catalog_id
                    && native.map == metadata.native_map,
                "world native context differs from its loaded import contract"
            );
        }
        let snapshot = WorldSnapshot {
            schema_version: if mode.relationship_activation.is_some() {
                SNAPSHOT_SCHEMA_RELATIONSHIPS
            } else if mode.imported.is_some() {
                SNAPSHOT_SCHEMA_C001_INERT
            } else {
                SNAPSHOT_SCHEMA_NATIVE
            },
            tick,
            entities: Vec::new(),
            preserved_prospect,
            native_world: Some(native),
            native_import: mode.imported.as_deref().cloned(),
            native_relationships: relationships,
            native_lifecycle: None,
            native_modifiers: None,
            native_owner_import: None,
            native_scalar_contracts: None,
            native_scalar_owner_import: None,
            native_inventory_contracts: None,
            native_inventories: None,
            native_inventory_owner_import: None,
            native_inventory_authority: None,
            native_players: None,
            player_inventory: None,
        };
        // capture_native validates every record against the immutable loaded
        // catalog. Storage independently validates the serialized snapshot;
        // recompiling that catalog again on this thread adds no check here.
        return Ok(snapshot);
    }
    crate::native_runtime::ensure_no_relationship_state(world)?;
    ensure!(
        !world.contains_resource::<crate::native_runtime::NativeWorldContext>(),
        "foundation world contains an unexpected native catalog context"
    );
    let actual_inventory_activation = world
        .get_resource::<crate::native_player_runtime::PlayerRegistry>()
        .and_then(|r| r.inventory_capture_identity());
    ensure!(
        match (
            &mode.player_inventory_activation,
            &actual_inventory_activation
        ) {
            (None, None) => true,
            (Some(expected), Some(actual)) => Arc::ptr_eq(expected, actual),
            _ => false,
        },
        "player inventory registry differs from activation"
    );
    ensure!(
        world
            .get_resource::<crate::native_player_runtime::PlayerRegistry>()
            .and_then(|r| r.inventory_binding())
            == mode.player_inventory,
        "player inventory resource differs from activation"
    );
    ensure!(
        match (
            &mode.players,
            world.get_resource::<crate::native_player_runtime::PlayerRegistry>()
        ) {
            (None, None) => true,
            (Some(expected), Some(registry)) => registry.context_matches(expected),
            _ => false,
        },
        "player checkpoint context differs from activation"
    );
    let player_inventory = world
        .get_resource::<crate::native_player_runtime::PlayerRegistry>()
        .and_then(|r| r.inventory_snapshot());
    let players = match (
        &mode.players,
        world.get_resource::<crate::native_player_runtime::PlayerRegistry>(),
    ) {
        (Some(_), Some(registry)) => {
            let players = registry.snapshot();
            players.validate()?;
            Some(players)
        }
        (None, None) => None,
        _ => bail!("player checkpoint resource differs from activation"),
    };
    let inventory_schema = mode
        .player_inventory
        .as_ref()
        .map(|binding| binding.mode.snapshot_schema());
    // Domain identity opts an entity into the current native snapshot schema.
    // Missing required data is an incomplete world, not a despawn to persist.
    let mut entities = Vec::new();
    let mut missing_positions = BTreeSet::new();
    let mut unpositioned_doors = Vec::new();
    for (id, position, door) in world
        .query::<(&DomainId, Option<&Position>, Option<&DoorState>)>()
        .iter(world)
    {
        if let Some(position) = position {
            entities.push(EntityRecord {
                door: door.copied(),
                id: *id,
                position: *position,
            });
        } else {
            ensure!(
                id.0 != 0 && missing_positions.insert(*id),
                invalid_incomplete_domain_id(*id)
            );
            if door.is_some() {
                unpositioned_doors.push(*id);
            }
        }
    }
    entities.sort_by_key(|entity| entity.id);
    // Sharing the immutable section keeps capture cheap; the worker writes its
    // held encoding only when no verified sidecar already holds it.
    let snapshot = WorldSnapshot {
        schema_version: if let Some(schema) = inventory_schema {
            schema
        } else if players.is_some() {
            SNAPSHOT_SCHEMA_PLAYERS
        } else if preserved_prospect.is_some() {
            SNAPSHOT_SCHEMA_REFERENCED
        } else {
            SNAPSHOT_SCHEMA_DOMAIN
        },
        tick,
        entities,
        preserved_prospect,
        native_world: None,
        native_import: None,
        native_relationships: None,
        native_lifecycle: None,
        native_modifiers: None,
        native_owner_import: None,
        native_scalar_contracts: None,
        native_scalar_owner_import: None,
        native_inventory_contracts: None,
        native_inventories: None,
        native_inventory_owner_import: None,
        native_inventory_authority: None,
        native_players: players,
        player_inventory,
    };
    // Report a retryable refusal only after checking the available state. An
    // incomplete entity can also share an ID with a fully populated entity.
    snapshot.validate_with_unpositioned_doors(&unpositioned_doors)?;
    if let Some(first) = missing_positions.first() {
        for missing in &missing_positions {
            ensure!(
                snapshot
                    .entities
                    .binary_search_by_key(missing, |entity| entity.id)
                    .is_err(),
                invalid_incomplete_domain_id(*missing)
            );
        }
        validate_positioned_objects(world, &snapshot, None, &missing_positions)?;
        return Err(IncompleteDomainEntity { id: first.0 }.into());
    }
    validate_shared_positions(world, &snapshot, None)?;
    Ok(snapshot)
}

// Snapshots need not be sorted on input. Their IDs were checked for
// uniqueness, and the declaration has at most 32 objects in ID order.
pub(crate) fn validate_doors(records: &[EntityRecord], expected: &[u64]) -> Result<()> {
    validate_door_membership(records, &[], expected)
}

fn validate_door_membership(
    records: &[EntityRecord],
    unpositioned: &[DomainId],
    expected: &[u64],
) -> Result<()> {
    let mut count = 0;
    let positioned = records
        .iter()
        .filter_map(|record| record.door.map(|_| record.id));
    for id in positioned.chain(unpositioned.iter().copied()) {
        ensure!(
            expected.binary_search(&id.0).is_ok(),
            "undeclared door state on entity {}",
            id.0
        );
        count += 1;
    }
    ensure!(count == expected.len(), "missing declared door state");
    Ok(())
}

/// Keep the same capture contract during a move, autosave and final save,
/// including after network teardown has removed the replication components.
pub(crate) fn validate_shared_positions(
    world: &World,
    snapshot: &WorldSnapshot,
    motion: Option<crate::network::shared_objects::ObjectMotion<'_>>,
) -> Result<()> {
    validate_positioned_objects(world, snapshot, motion, &BTreeSet::new())
}

// A missing position must not hide an invalid position on another object.
fn validate_positioned_objects(
    world: &World,
    snapshot: &WorldSnapshot,
    motion: Option<crate::network::shared_objects::ObjectMotion<'_>>,
    missing: &BTreeSet<DomainId>,
) -> Result<()> {
    let mode = world
        .get_resource::<SnapshotMode>()
        .context("missing snapshot mode")?;
    let mut positions = Vec::with_capacity(mode.shared_object_bounds.len());
    let mut open_doors = Vec::new();
    for (index, object) in mode.shared_objects.iter().enumerate() {
        if missing.contains(&DomainId(object.id)) {
            // A fixed object can only return to its declared place, so its
            // box still has to stay clear.
            if !object.movable && !mode.shared_object_bounds.is_empty() {
                positions.push(crate::network::shared_objects::record(object).position);
            }
            continue;
        }
        let at = snapshot
            .entities
            .binary_search_by_key(&object.id, |entity| entity.id.0)
            .map_err(|_| anyhow::anyhow!("network.shared_objects[{index}] missing from capture"))?;
        crate::network::shared_objects::validate_position(
            index,
            object,
            snapshot.entities[at].position,
        )?;
        if !mode.shared_object_bounds.is_empty() {
            positions.push(snapshot.entities[at].position);
            if motion.is_some()
                && snapshot.entities[at]
                    .door
                    .is_some_and(|s| s != DoorState::Closed)
            {
                open_doors.push(object.id);
            }
        }
    }
    let available;
    let bounds = if positions.len() == mode.shared_object_bounds.len() {
        &mode.shared_object_bounds[..]
    } else {
        available = mode
            .shared_object_bounds
            .iter()
            .copied()
            .filter(|bounds| {
                !missing.contains(&DomainId(bounds.id))
                    || mode
                        .shared_objects
                        .iter()
                        .any(|object| object.id == bounds.id && !object.movable)
            })
            .collect::<Vec<_>>();
        &available
    };
    crate::network::shared_objects::check_live_bounds(
        bounds,
        &positions,
        &mode.spawn_points,
        mode.player_body,
        motion,
        &open_doors,
    )
}
