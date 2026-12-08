//! The capture decoder against synthetic datagrams built with this
//! repository's own writers: no private capture is read.
#[allow(dead_code)]
#[path = "../../examples/capture_decode.rs"]
mod decoder;

#[path = "../../examples/native_join_probe/capture.rs"]
mod private_native_capture;

use std::fs;

use anyhow::Result;
use icarus_bevy::experimental::{
    actor_channel::{
        ActorBunchBody, ActorChannelCodec, ActorChannelLimits, BlockTarget, CompressedRotator,
        ContentBlock, DynamicSpawn, GuidExport, NetGuidRef, SpawnRecord, SpawnVector,
        SubObjectClass, encode_actor_bunch_body, write_export_prefix,
    },
    archive::ByteOrder,
    packet::{
        BitWriter, Bunch, BunchHeader, BunchLimits, Name, Packet, PacketConfig, PacketHeader,
        Payload, Receiver, write_packet,
    },
    peer_lab::PeerLabConfig,
};
use serde_json::{Value, json};

const ACTOR_NAME: u32 = 102;

#[test]
fn private_selected_capture_path_preflight_and_count_only_summary() -> Result<()> {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let root = tempfile::tempdir()?;
    let work = root.path().join("work");
    fs::create_dir(&work)?;
    // Disabled mode does not even inspect a missing work root.
    assert!(private_native_capture::prepare(None, &root.path().join("missing"))?.is_none());
    let output = work.join("selected.jsonl");
    let mut sink = private_native_capture::prepare(Some(&output), &work)?.unwrap();
    assert_eq!(fs::metadata(&output)?.permissions().mode() & 0o777, 0o600);
    assert!(private_native_capture::prepare(Some(&output), &work).is_err());
    assert!(private_native_capture::prepare(Some(&root.path().join("outside")), &work).is_err());
    assert!(private_native_capture::prepare(Some(&work.join("../escaped")), &work).is_err());
    assert!(private_native_capture::prepare(Some(&work.join("missing/file")), &work).is_err());
    let outside = root.path().join("preserve");
    fs::write(&outside, "authored sentinel")?;
    let link = work.join("link");
    symlink(&outside, &link)?;
    assert!(private_native_capture::prepare(Some(&link), &work).is_err());
    let dangling = work.join("dangling");
    symlink(work.join("absent"), &dangling)?;
    assert!(private_native_capture::prepare(Some(&dangling), &work).is_err());
    symlink(&work, work.join("linked-parent"))?;
    assert!(
        private_native_capture::prepare(Some(&work.join("linked-parent/file")), &work).is_err()
    );
    assert_eq!(fs::read_to_string(&outside)?, "authored sentinel");
    assert!(!root.path().join("escaped").exists());
    assert!(!root.path().join("outside").exists());
    assert!(!work.join("absent").exists());
    let running = serde_json::to_value(sink.counts())?;
    assert!(running.as_object().unwrap().values().all(Value::is_u64));
    assert_eq!(running["incomplete"], 1);
    let mut disabled_summary = json!({"event": "authored"});
    private_native_capture::add_counts(&mut disabled_summary, None, false);
    assert_eq!(disabled_summary, json!({"event": "authored"}));
    private_native_capture::add_counts(&mut disabled_summary, Some(sink.counts()), false);
    assert_eq!(disabled_summary["private_rpc82_capture"], running);
    assert_eq!(sink.finish().incomplete, 0);
    assert_eq!(fs::metadata(output)?.len(), 0);
    Ok(())
}

fn config() -> PacketConfig {
    PacketConfig {
        magic_bits: 0,
        receiver: Receiver::Client,
        limits: BunchLimits {
            max_channels: 32_767,
            ..PeerLabConfig::default().packet.packet.limits
        },
    }
}

fn codec() -> ActorChannelCodec {
    ActorChannelCodec {
        engine_net_version: 17,
        exports_enabled: false,
        has_level: true,
        order: ByteOrder::Little,
        limits: ActorChannelLimits::default(),
    }
}

fn header(reliable_sequence: Option<u32>) -> BunchHeader {
    BunchHeader {
        control: false,
        open: false,
        close: false,
        close_reason: None,
        paused: false,
        reliable: reliable_sequence.is_some(),
        channel_index: 3,
        has_package_map_exports: false,
        has_must_be_mapped_guids: false,
        partial: false,
        reliable_sequence_raw: reliable_sequence,
        partial_initial: false,
        partial_final: false,
        channel_name: reliable_sequence.map(|_| Name::Hardcoded(ACTOR_NAME)),
    }
}

fn datagram(sequence: u16, bunches: Vec<Bunch>) -> Result<String> {
    let packet = Packet {
        magic: 0,
        header: PacketHeader {
            sequence,
            acked_sequence: 0,
            history: vec![0],
        },
        info: None,
        bunches,
    };
    Ok(write_packet(&packet, &config())?
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

/// One export: GUID 5 with path and checksum flags, a null outer, a narrow
/// path and a checksum; then a GUID whose checksum flag stands without a path.
fn export_payload() -> Payload {
    let mut writer = BitWriter::new();
    writer.write_bit(false);
    writer.write_u32(2);
    writer.write_int_packed(5);
    writer.write_bits(0x05, 8);
    writer.write_int_packed(0);
    let path = b"/Synthetic/Archetype\0";
    writer.write_u32(path.len() as u32);
    writer.write_bytes(path);
    writer.write_u32(0x1234_5678);
    writer.write_int_packed(3);
    writer.write_bits(0x04, 8);
    Payload::from_writer(writer)
}

fn actor_block(bits: u32) -> ContentBlock {
    let mut payload = BitWriter::new();
    payload.write_bits(0x2a, bits);
    ContentBlock {
        has_rep_layout: true,
        target: BlockTarget::Actor,
        payload: Payload::from_writer(payload),
    }
}

fn spawn_body() -> Result<Payload> {
    let body = ActorBunchBody {
        spawn: Some(SpawnRecord {
            actor: NetGuidRef::plain(2),
            dynamic: Some(DynamicSpawn {
                archetype: NetGuidRef::plain(5),
                level: Some(NetGuidRef::plain(3)),
                location: Some(SpawnVector::Quantized {
                    bits: 19,
                    components: [1 << 20, (1 << 20) + 10, (1 << 20) - 1000],
                }),
                rotation: Some(CompressedRotator::from_degrees(0.0, 90.0, 0.0)?),
                scale: None,
                velocity: None,
            }),
        }),
        blocks: vec![actor_block(8)],
    };
    encode_actor_bunch_body(&body, &codec())
}

/// Reliable partial open with an export-only initial part and a data final
/// part, a resend of the final part, then an unreliable update.
fn synthetic_capture() -> Result<String> {
    let initial = Bunch {
        header: BunchHeader {
            control: true,
            open: true,
            has_package_map_exports: true,
            partial: true,
            partial_initial: true,
            ..header(Some(100))
        },
        payload: export_payload(),
    };
    let last = Bunch {
        header: BunchHeader {
            partial: true,
            partial_final: true,
            ..header(Some(101))
        },
        payload: spawn_body()?,
    };
    let update = Bunch {
        header: header(None),
        payload: encode_actor_bunch_body(
            &ActorBunchBody {
                spawn: None,
                blocks: vec![actor_block(5)],
            },
            &codec(),
        )?,
    };
    let lines = [
        json!({"event":"join_sent"}),
        json!({"event":"reply", "ms":1, "hex":datagram(10, vec![initial])?}),
        json!({"event":"reply", "ms":2, "hex":datagram(11, vec![last.clone()])?}),
        json!({"event":"reply", "ms":3, "hex":datagram(12, vec![last])?}),
        json!({"event":"reply", "ms":4, "hex":datagram(14, vec![update])?}),
    ];
    Ok(lines.iter().map(|line| format!("{line}\n")).collect())
}

fn at<'a>(report: &'a Value, pointer: &str) -> &'a Value {
    report
        .pointer(pointer)
        .unwrap_or_else(|| panic!("missing {pointer}"))
}

#[test]
fn handler_frames_do_not_consume_connection_sequences_or_expose_credentials() -> Result<()> {
    use icarus_bevy::experimental::{
        handshake::initial_request,
        steam_auth::{SteamAuthMessage, encode_datagram},
    };
    let root = tempfile::tempdir()?;
    let work = root.path().join("work");
    fs::create_dir(&work)?;
    let input = work.join("probe.jsonl");
    let hex = |bytes: Vec<u8>| bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
    let handler = [
        initial_request().to_vec(),
        encode_datagram(
            &SteamAuthMessage::UserData {
                ticket: "123456ABCDEF".encode_utf16().collect(),
                steam_id: 42,
            },
            ByteOrder::Little,
            0,
            0,
        )?,
        encode_datagram(
            &SteamAuthMessage::Result { accepted: true },
            ByteOrder::Little,
            0,
            0,
        )?,
    ];
    let mut rows = vec![json!({"event":"reply", "hex":datagram(10, vec![])?})];
    rows.extend(
        handler
            .into_iter()
            .map(|frame| json!({"event":"reply", "hex":hex(frame)})),
    );
    rows.push(json!({"event":"reply", "hex":datagram(11, vec![])?}));
    fs::write(
        &input,
        rows.iter()
            .map(|row| format!("{row}\n"))
            .collect::<String>(),
    )?;
    let detail = work.join("detail.jsonl");
    let report = decoder::run_in(&input, &detail, &work)?;
    assert_eq!(at(&report, "/wire/datagrams"), 5);
    assert_eq!(at(&report, "/wire/packets_decoded"), 2);
    assert_eq!(at(&report, "/wire/packets_missing"), 0);
    assert_eq!(at(&report, "/wire/stateless_handshakes"), 1);
    assert_eq!(at(&report, "/wire/auth_messages/user_data"), 1);
    assert_eq!(at(&report, "/wire/auth_messages/result_success"), 1);
    assert!(!report.to_string().contains("123456ABCDEF"));
    assert!(!fs::read_to_string(detail)?.contains("123456ABCDEF"));
    Ok(())
}

#[test]
fn reassembles_partials_and_separates_the_export_hypothesis() -> Result<()> {
    let root = tempfile::tempdir()?;
    let work = root.path().join("work");
    fs::create_dir(&work)?;
    let input = work.join("probe.jsonl");
    fs::write(&input, synthetic_capture()?)?;
    let report = decoder::run_in(&input, &work.join("detail.jsonl"), &work)?;

    assert_eq!(at(&report, "/input/replies"), 4);
    assert_eq!(at(&report, "/wire/packets_decoded"), 4);
    assert_eq!(at(&report, "/wire/packets_missing"), 1);
    assert_eq!(at(&report, "/wire/reliable_delivered"), 2);
    assert_eq!(at(&report, "/wire/reliable_duplicates"), 1);
    assert_eq!(at(&report, "/wire/channels_opened"), 1);
    assert_eq!(at(&report, "/wire/opened_names/hardcoded:102"), 1);

    let strict = at(&report, "/passes/strict");
    assert_eq!(at(strict, "/partial/completed"), 1);
    assert_eq!(
        at(
            strict,
            "/actor/hardcoded:102/open_failed/data unknown: export prefix unparsed (layout undocumented)"
        ),
        1
    );
    assert_eq!(at(strict, "/actor/hardcoded:102/update_parsed"), 1);
    assert_eq!(at(strict, "/spawn/records"), 0);

    let hypothesis = at(&report, "/passes/export_hypothesis");
    assert_eq!(at(hypothesis, "/exports/parsed"), 1);
    assert_eq!(at(hypothesis, "/exports/codec_reader_parsed"), 1);
    assert_eq!(at(hypothesis, "/exports/codec_reencoded_exact"), 1);
    assert_eq!(at(hypothesis, "/exports/with_path"), 1);
    assert_eq!(at(hypothesis, "/exports/without_path"), 1);
    assert_eq!(at(hypothesis, "/exports/leftover_bits_after_exports"), 0);
    assert_eq!(at(hypothesis, "/partial/completed_parts/2"), 1);
    assert_eq!(at(hypothesis, "/partial/codec_resplit_exact"), 1);
    assert_eq!(at(hypothesis, "/actor/hardcoded:102/open_parsed"), 1);
    assert_eq!(at(hypothesis, "/actor/hardcoded:102/update_parsed"), 1);
    assert_eq!(at(hypothesis, "/level_gate/with_level_only"), 1);
    assert_eq!(
        at(hypothesis, "/spawn/archetype_resolved_by_earlier_export"),
        1
    );
    assert_eq!(at(hypothesis, "/spawn/location/finite_within_1e6"), 1);
    assert_eq!(at(hypothesis, "/spawn/location/z/min"), -100.0);
    assert_eq!(at(hypothesis, "/spawn/yaw_degrees/max"), 90.0);
    assert_eq!(at(hypothesis, "/blocks/total"), 2);
    Ok(())
}

#[test]
fn zero_bit_subobject_blocks_require_classification_and_separate_lifecycle_counts() -> Result<()> {
    let mut exp = BitWriter::new();
    exp.write_bit(false);
    exp.write_u32(2);
    exp.write_int_packed(10);
    exp.write_bits(0x01, 8);
    exp.write_int_packed(0);
    let known_path = b"BPC_AccumulationComponent\0";
    exp.write_u32(known_path.len() as u32);
    exp.write_bytes(known_path);
    exp.write_int_packed(12);
    exp.write_bits(0x01, 8);
    exp.write_int_packed(0);
    let unknown_path = b"UnknownSyntheticSubObject\0";
    exp.write_u32(unknown_path.len() as u32);
    exp.write_bytes(unknown_path);

    let initial = Bunch {
        header: BunchHeader {
            control: true,
            open: true,
            has_package_map_exports: true,
            partial: true,
            partial_initial: true,
            ..header(Some(100))
        },
        payload: Payload::from_writer(exp),
    };
    let body = ActorBunchBody {
        spawn: Some(SpawnRecord {
            actor: NetGuidRef::plain(3),
            dynamic: None,
        }),
        blocks: vec![
            ContentBlock {
                has_rep_layout: false,
                target: BlockTarget::SubObject {
                    object: NetGuidRef::plain(10),
                    class: SubObjectClass::StablyNamed,
                },
                payload: Payload::from_writer(BitWriter::new()),
            },
            ContentBlock {
                has_rep_layout: false,
                target: BlockTarget::SubObject {
                    object: NetGuidRef::plain(12),
                    class: SubObjectClass::StablyNamed,
                },
                payload: Payload::from_writer(BitWriter::new()),
            },
        ],
    };
    let last = Bunch {
        header: BunchHeader {
            partial: true,
            partial_final: true,
            ..header(Some(101))
        },
        payload: encode_actor_bunch_body(&body, &codec())?,
    };
    let lines = [
        json!({"event":"reply", "ms":1, "hex":datagram(10, vec![initial])?}),
        json!({"event":"reply", "ms":2, "hex":datagram(11, vec![last])?}),
    ];
    let capture: String = lines.iter().map(|line| format!("{line}\n")).collect();

    let root = tempfile::tempdir()?;
    let work = root.path().join("work");
    fs::create_dir(&work)?;
    let input = work.join("probe.jsonl");
    fs::write(&input, capture)?;
    let report = decoder::run_in(&input, &work.join("detail.jsonl"), &work)?;

    let rep = at(&report, "/passes/export_hypothesis/rep_replay");
    assert_eq!(at(rep, "/subobject_lifecycle_blocks_attempted"), 1);
    assert_eq!(at(rep, "/subobject_lifecycle_blocks_decoded"), 1);
    assert_eq!(at(rep, "/subobject_lifecycle_blocks_reencoded_exact"), 1);
    assert_eq!(at(rep, "/custom_delta_blocks_attempted"), 0);
    assert_eq!(at(rep, "/custom_delta_blocks_reencoded_exact"), 0);
    assert_eq!(
        at(
            rep,
            "/unclassified_subobject_targets/UnknownSyntheticSubObject"
        ),
        1
    );
    assert_eq!(at(rep, "/all_blocks_coverage_complete"), false);
    Ok(())
}

#[test]
fn refuses_detail_output_outside_work() -> Result<()> {
    let root = tempfile::tempdir()?;
    let input = root.path().join("probe.jsonl");
    fs::write(&input, "")?;
    assert!(decoder::run(&input, &root.path().join("detail.jsonl")).is_err());
    // A `work` ancestor elsewhere does not count: only the given work root does.
    let repo = root.path().join("work/repo");
    fs::create_dir_all(repo.join("docs"))?;
    fs::create_dir_all(repo.join("work"))?;
    let outside = repo.join("docs/detail.jsonl");
    assert!(decoder::run_in(&input, &outside, &repo.join("work")).is_err());
    assert!(decoder::run_in(&input, &repo.join("work/detail.jsonl"), &repo.join("work")).is_ok());
    Ok(())
}

#[test]
fn private_values_follow_same_class_subobjects_across_reordered_updates() -> Result<()> {
    use icarus_bevy::experimental::{
        release::ReleaseProfile,
        rep_layout::{
            PropertyStream, RepEntry, RepLayoutCodec, RepValue, encode_rep_properties,
            modifier_state_component_rep_layout,
        },
    };

    let mut export = BitWriter::new();
    export.write_bit(false);
    export.write_u32(1);
    export.write_int_packed(5);
    export.write_bits(0x01, 8);
    export.write_int_packed(0);
    let class = b"ModifierStateComponent\0";
    export.write_u32(class.len() as u32);
    export.write_bytes(class);
    let initial = Bunch {
        header: BunchHeader {
            control: true,
            open: true,
            has_package_map_exports: true,
            partial: true,
            partial_initial: true,
            ..header(Some(100))
        },
        payload: Payload::from_writer(export),
    };
    let block = |guid: u32, uid: Option<i32>, remaining: u16| -> Result<ContentBlock> {
        let mut entries = Vec::new();
        if let Some(uid) = uid {
            entries.push(RepEntry {
                handle: 5,
                checksum: None,
                value: RepValue::Int(uid),
            });
        }
        entries.push(RepEntry {
            handle: 8,
            checksum: None,
            value: RepValue::UInt16(remaining),
        });
        Ok(ContentBlock {
            has_rep_layout: true,
            target: BlockTarget::SubObject {
                object: NetGuidRef::plain(guid),
                class: SubObjectClass::Class(NetGuidRef::plain(5)),
            },
            payload: encode_rep_properties(
                &PropertyStream {
                    entries,
                    terminator_checksum: None,
                },
                &modifier_state_component_rep_layout(),
                &RepLayoutCodec {
                    actor: codec(),
                    checksums: false,
                    limits: Default::default(),
                },
            )?,
        })
    };
    let opened = Bunch {
        header: BunchHeader {
            partial: true,
            partial_final: true,
            ..header(Some(101))
        },
        payload: encode_actor_bunch_body(
            &ActorBunchBody {
                spawn: Some(SpawnRecord {
                    actor: NetGuidRef::plain(3),
                    dynamic: None,
                }),
                blocks: vec![block(10, Some(9001), 100)?, block(12, Some(9002), 200)?],
            },
            &codec(),
        )?,
    };
    let updated = Bunch {
        header: header(Some(102)),
        payload: encode_actor_bunch_body(
            &ActorBunchBody {
                spawn: None,
                blocks: vec![block(12, None, 199)?, block(10, None, 99)?],
            },
            &codec(),
        )?,
    };
    let root = tempfile::tempdir()?;
    let work = root.path().join("work");
    fs::create_dir(&work)?;
    let input = work.join("probe.jsonl");
    let lines = [
        json!({"event":"reply", "ms":1, "hex":datagram(10, vec![initial])?}),
        json!({"event":"reply", "ms":2, "hex":datagram(11, vec![opened])?}),
        json!({"event":"reply", "ms":3, "hex":datagram(12, vec![updated])?}),
    ];
    fs::write(
        &input,
        lines
            .iter()
            .map(|line| format!("{line}\n"))
            .collect::<String>(),
    )?;
    let ordinary = work.join("ordinary.jsonl");
    let ordinary_report = decoder::run_in(&input, &ordinary, &work)?;
    assert!(!fs::read_to_string(ordinary)?.contains("\"object_guid\""));

    let detail = work.join("values.jsonl");
    let report = decoder::run_recording(
        &input,
        &detail,
        &work,
        &ReleaseProfile::fixture("3.0.32"),
        Some(3),
    )?;
    assert_eq!(report["passes"], ordinary_report["passes"]);
    assert_eq!(report["wire"], ordinary_report["wire"]);
    let rows: Vec<Value> = fs::read_to_string(detail)?
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?;
    let values: Vec<_> = rows
        .iter()
        .filter(|row| {
            row["pass"] == "export_hypothesis"
                && matches!(
                    row["kind"].as_str(),
                    Some("open_block_values" | "update_block_values")
                )
        })
        .collect();
    assert_eq!(values.len(), 4);
    for (row, (guid, ms, remaining)) in
        values
            .iter()
            .zip([(10, 2, 100), (12, 2, 200), (12, 3, 199), (10, 3, 99)])
    {
        assert_eq!(row["object_guid"], guid);
        assert_eq!(row["ms"], ms);
        assert!(row["object_path"].is_null());
        assert_eq!(row["class_path"], "ModifierStateComponent");
        let properties = row["values"]["Ok"]["properties"].as_array().unwrap();
        let timer = properties.iter().find(|entry| entry[0] == 8).unwrap();
        assert_eq!(timer[1]["uint16"], remaining);
    }
    Ok(())
}

#[test]
fn inbound_metadata_keeps_unknown_targets_opaque_and_bounds_known_fields() -> Result<()> {
    let mut writer = BitWriter::new();
    writer.write_bit(true);
    let malformed = Payload::from_writer(writer);
    assert_eq!(
        decoder::inbound_field_metadata(&malformed, None, 8, 1)?["framing_disposition"],
        "unknown_target_opaque"
    );
    assert!(decoder::inbound_field_metadata(&malformed, Some(183), 8, 1).is_err());
    assert!(decoder::inbound_field_metadata(&malformed, None, 0, 1).is_err());
    assert!(decoder::inbound_field_metadata(&malformed, Some(0), 8, 1).is_err());
    Ok(())
}

fn inbound_config() -> decoder::InboundConfig {
    decoder::InboundConfig {
        controller_channel: 3,
        engine_net_version: 17,
        byte_order: decoder::InboundByteOrder::Little,
        backend_proxy_guid: 10,
        player_data_guid: 12,
        bestiary_guid: 14,
        limits: decoder::InboundLimits::default(),
    }
}

fn inbound_datagram(sequence: u16, bunches: Vec<Bunch>) -> Result<String> {
    let mut config = config();
    config.receiver = Receiver::Server;
    // A client-bound decoder would consume a nonexistent frame-time byte and
    // misframe this packet. Exercise Receiver::Server rather than just its CLI.
    let packet = Packet {
        magic: 0,
        header: PacketHeader {
            sequence,
            acked_sequence: 0,
            history: vec![0],
        },
        info: Some(icarus_bevy::experimental::packet::PacketInfo {
            jitter_clock: 7,
            has_frame_time: true,
            server_frame_time: None,
        }),
        bunches,
    };
    Ok(write_packet(&packet, &config)?
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

fn inbound_row(ms: u64, sequence: u16, bunches: Vec<Bunch>) -> Result<Value> {
    Ok(
        json!({"event":"datagram", "direction":"client_to_server", "ms":ms,
        "hex":inbound_datagram(sequence, bunches)?}),
    )
}

fn field_payload(index: u32, bound: u32) -> Result<Payload> {
    use icarus_bevy::experimental::rep_rpc::{FieldHeader, write_field_header};
    let mut secret = BitWriter::new();
    secret.write_bytes(b"SYNTHETIC_PLAYER_ID");
    let mut writer = BitWriter::new();
    write_field_header(
        &mut writer,
        &FieldHeader {
            index,
            payload: Payload::from_writer(secret),
        },
        bound,
    )?;
    Ok(Payload::from_writer(writer))
}

fn inbound_block(guid: Option<u32>, payload: Payload) -> ContentBlock {
    ContentBlock {
        has_rep_layout: false,
        target: guid.map_or(BlockTarget::Actor, |guid| BlockTarget::SubObject {
            object: NetGuidRef::plain(guid),
            class: SubObjectClass::ClientSent,
        }),
        payload,
    }
}

fn inbound_bunch(raw: Option<u32>, blocks: Vec<ContentBlock>) -> Result<Bunch> {
    Ok(Bunch {
        header: header(raw),
        payload: encode_actor_bunch_body(
            &ActorBunchBody {
                spawn: None,
                blocks,
            },
            &codec(),
        )?,
    })
}

fn inbound_actor(raw: Option<u32>) -> Result<Bunch> {
    inbound_bunch(raw, vec![inbound_block(None, field_payload(124, 183)?)])
}

fn json_lines(rows: &[Value]) -> String {
    rows.iter().map(|row| format!("{row}\n")).collect()
}

fn run_inbound_rows(
    rows: &[Value],
    config: &decoder::InboundConfig,
) -> Result<(Value, Vec<Value>)> {
    use icarus_bevy::experimental::release::ReleaseProfile;
    let root = tempfile::tempdir()?;
    let work = root.path().join("work");
    fs::create_dir(&work)?;
    let input = work.join("authored.jsonl");
    let output = work.join("metadata.jsonl");
    fs::write(&input, json_lines(rows))?;
    let report = decoder::run_inbound_metadata(
        &input,
        &output,
        &work,
        &ReleaseProfile::fixture("3.0.32"),
        config,
    )?;
    let rows = fs::read_to_string(output)?
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<Vec<Value>, _>>()?;
    Ok((report, rows))
}

#[test]
fn pawn_position_cli_redacts_rejected_arguments_in_both_flag_forms() {
    use decoder::CliParseError;

    const PRIVATE_VALUE: &str = "authored-private-value";
    let common = [
        "capture_decode",
        "work/authored-input.jsonl",
        "work/authored-output.jsonl",
        "--engine-net-version",
        PRIVATE_VALUE,
        "--release-profile",
        "work/authored-profile.toml",
        "--byte-order",
        "big",
    ];
    let parse = |extra: &[&str]| {
        decoder::parse_cli_options(
            common
                .into_iter()
                .chain(extra.iter().copied())
                .map(Into::into)
                .collect(),
        )
    };
    for scope_args in [
        &["--pawn-position-scope", "work/authored-scope.json"][..],
        &["--pawn-position-scope=work/authored-scope.json"][..],
    ] {
        let Err(CliParseError::Redacted { message, exit_code }) = parse(scope_args) else {
            panic!("expected redacted engine network version error")
        };
        assert_eq!(message, "invalid pawn position arguments; see --help");
        assert_eq!(exit_code, 2);
    }
    let Err(CliParseError::Clap(error)) = parse(&[]) else {
        panic!("expected ordinary engine network version error")
    };
    assert_eq!(error.kind(), clap::error::ErrorKind::ValueValidation);
    assert!(error.to_string().contains(PRIVATE_VALUE));
    let Err(CliParseError::Clap(help)) = decoder::parse_cli_options(
        [
            "capture_decode",
            "--pawn-position-scope=work/authored-scope.json",
            "--help",
        ]
        .into_iter()
        .map(Into::into)
        .collect(),
    ) else {
        panic!("expected help")
    };
    assert_eq!(help.kind(), clap::error::ErrorKind::DisplayHelp);
    assert_eq!(help.exit_code(), 0);
}

#[test]
fn inbound_pawn_positions_observe_only_the_bound_unbased_walking_moves() -> Result<()> {
    use std::{os::unix::fs::PermissionsExt, path::Path};

    use icarus_bevy::experimental::{
        character_move::{
            MOVEMENT_MODE_FALLING, MOVEMENT_MODE_WALKING, MoveFields, NewMove, PackedMove,
            move_response_codec, write_server_move_packed,
        },
        handshake::{LegacyHandshake, encode, initial_request},
        release::ReleaseProfile,
        rep_layout::{NetworkName, VectorPacking, quantize_vector},
        rep_rpc::{
            BP_ICARUS_PLAYER_CHARACTER_SURVIVAL_FIELD_INDEX_BOUND, FieldHeader,
            SERVER_MOVE_PACKED_FIELD_INDEX, write_field_header,
        },
        sequencing::{SEQUENCE_MASK, split_outgoing_bunch},
        session_open::compose_controller_possession_update,
    };
    use sha2::{Digest, Sha256};

    const ACK_ROW: usize = 3;
    const OPEN_ROW: usize = 4;
    const INITIAL_RESEND_ROW: usize = 5;
    const OPEN_FINAL_ROW: usize = 6;
    const FIRST_CLIENT_DATA_ROW: usize = 7;
    const POSSESSION_ROW: usize = 8;
    const POSSESSION_DATAGRAM: usize = POSSESSION_ROW + 1;
    const OPEN_RESEND_ROW: usize = 9;
    const FIRST_MOVE_ROW: usize = 10;
    const RELIABLE_MOVE_ROW: usize = 19;
    const EXPLICIT_WALKING_ROW: usize = 20;

    let profile = Path::new(env!("CARGO_MANIFEST_DIR")).join("config/release.toml");
    let release = ReleaseProfile::load(&profile)?;
    let codec = move_response_codec(release.engine_network_version, ByteOrder::Big);
    let fields = MoveFields {
        timestamp: 1.5,
        acceleration: quantize_vector([0.0; 3], VectorPacking::NetQuantize10)?,
        location: quantize_vector([100.0, -200.0, 50.25], VectorPacking::NetQuantize100)?,
        rotation: CompressedRotator {
            pitch: None,
            yaw: None,
            roll: None,
        },
        flags: None,
    };
    let mut previous = fields.clone();
    previous.location = quantize_vector([3.0; 3], VectorPacking::NetQuantize100)?;
    let walking = PackedMove {
        new: NewMove {
            fields,
            base: None,
            bone: None,
            mode: None,
        },
        pending: Some((false, previous.clone())),
        old: Some(previous),
        disable_combined: false,
    };
    let pawn = |packed: &PackedMove, guid, malformed_tail, move_count| -> Result<Bunch> {
        let mut writer = BitWriter::new();
        let field = FieldHeader {
            index: SERVER_MOVE_PACKED_FIELD_INDEX,
            payload: write_server_move_packed(packed, &codec)?,
        };
        for _ in 0..move_count {
            write_field_header(
                &mut writer,
                &field,
                BP_ICARUS_PLAYER_CHARACTER_SURVIVAL_FIELD_INDEX_BOUND,
            )?;
        }
        if malformed_tail {
            writer.write_bit(true);
        }
        inbound_bunch(
            None,
            vec![inbound_block(guid, Payload::from_writer(writer))],
        )
    };
    let s2c = |ms, sequence, bunches| -> Result<Value> {
        Ok(
            json!({"event":"datagram", "direction":"server_to_client", "ms":ms,
            "hex":datagram(sequence, bunches)?}),
        )
    };
    let handshake_row = |direction, ms, packet: [u8; 29]| {
        json!({"event":"datagram", "direction":direction, "ms":ms,
            "hex":packet.iter().map(|byte| format!("{byte:02x}")).collect::<String>()})
    };
    let mut cookie = [0; 20];
    cookie[..4].copy_from_slice(&[0xff, 0x3f, 0xfe, 0x3f]);
    let challenge = LegacyHandshake {
        restart: false,
        secret_id: false,
        timestamp: 2.0,
        cookie,
    };
    let acknowledgement = LegacyHandshake {
        secret_id: true,
        timestamp: -1.0,
        ..challenge
    };
    let actor_open = |guid, sequence| -> Result<Bunch> {
        Ok(Bunch {
            header: BunchHeader {
                control: true,
                open: true,
                ..header(Some(sequence))
            },
            payload: encode_actor_bunch_body(
                &ActorBunchBody {
                    spawn: Some(SpawnRecord {
                        actor: NetGuidRef::plain(guid),
                        dynamic: Some(DynamicSpawn {
                            archetype: NetGuidRef::plain(201),
                            level: Some(NetGuidRef::plain(203)),
                            location: None,
                            rotation: None,
                            scale: None,
                            velocity: None,
                        }),
                    }),
                    blocks: Vec::new(),
                },
                &codec.actor,
            )?,
        })
    };
    let opening = actor_open(200, 1023)?;
    let mut export = BitWriter::new();
    let archetype = NetGuidRef {
        guid: 201,
        export: Some(GuidExport {
            no_load: false,
            path: None,
            checksum: None,
            bare_checksum_flag: false,
        }),
    };
    write_export_prefix(&mut export, &[archetype], &codec.actor)?;
    let parts = split_outgoing_bunch(&opening, &[Payload::from_writer(export)], 1024, None)?;
    let [open_initial, open_final] = parts.as_slice() else {
        panic!("two opening fragments")
    };
    let controller = release
        .player_controller_open_plan("/Game/Maps/Authored/Map", [0.0; 3])?
        .unwrap();
    let possession = Bunch {
        header: BunchHeader {
            channel_index: 2,
            ..header(Some(1))
        },
        payload: compose_controller_possession_update(200, &controller.actor_layout, &codec)?,
    };
    let good = pawn(&walking, None, false, 1)?;
    let mut explicit = walking.clone();
    explicit.new.mode = Some(MOVEMENT_MODE_WALKING);
    let mut based = walking.clone();
    based.new.base = Some(22);
    let mut bone_only = walking.clone();
    bone_only.new.bone = Some(NetworkName::Hardcoded(1));
    let mut falling = walking.clone();
    falling.new.mode = Some(MOVEMENT_MODE_FALLING);
    let mut invalid_timestamp = walking.clone();
    invalid_timestamp.new.fields.timestamp = f32::NAN;
    let mut other_channel = good.clone();
    other_channel.header.channel_index = 4;
    let mut partial = good.clone();
    partial.header.partial = true;
    partial.header.partial_initial = true;
    let reliable = Bunch {
        header: header(Some(1)),
        ..good.clone()
    };
    let close = Bunch {
        header: BunchHeader {
            control: true,
            close: true,
            close_reason: Some(0),
            ..header(Some(1))
        },
        payload: Payload::from_writer(BitWriter::new()),
    };
    let mut rows = vec![
        handshake_row("client_to_server", 0, initial_request()),
        handshake_row("server_to_client", 10, encode(&challenge)?),
        handshake_row("client_to_server", 20, encode(&challenge)?),
        handshake_row("server_to_client", 30, encode(&acknowledgement)?),
        s2c(100, 16383, vec![open_initial.clone()])?,
        s2c(125, 0, vec![open_initial.clone()])?,
        s2c(200, 1, vec![open_final.clone()])?,
        inbound_row(300, 16382, vec![good.clone()])?, // Before the possession anchor.
        s2c(400, 2, vec![possession])?,
        s2c(450, 3, vec![open_initial.clone(), open_final.clone()])?,
    ];
    let movements = [
        good.clone(),
        other_channel,
        pawn(&based, None, false, 1)?,
        pawn(&bone_only, None, false, 1)?,
        pawn(&falling, None, false, 1)?,
        pawn(&invalid_timestamp, None, false, 1)?,
        pawn(&walking, Some(22), false, 1)?,
        pawn(&walking, None, true, 1)?,
        partial,
        reliable,
        pawn(&explicit, None, false, 1)?,
        pawn(&walking, None, false, 2)?,
    ];
    for (index, movement) in movements.into_iter().enumerate() {
        rows.push(inbound_row(
            500 + 100 * index as u64,
            (16383 + index as u16) & SEQUENCE_MASK,
            vec![movement],
        )?);
    }
    let end = rows.len();
    rows.push(inbound_row(1700, 11, vec![good])?); // After the bound observation.
    rows.push(s2c(1800, 99, vec![close.clone()])?); // Gap and reuse past the cutoff.
    rows.push(s2c(1900, 100, vec![opening.clone()])?);

    let root = tempfile::tempdir()?;
    let input = root.path().join("datagrams.jsonl");
    let scope = root.path().join("scope.json");
    let output = root.path().join("positions.jsonl");
    let args_with_profile_and_engine = |output: &Path, profile: &Path, engine: u32| {
        vec![
            "capture_decode".into(),
            input.as_os_str().to_owned(),
            output.as_os_str().to_owned(),
            "--pawn-position-scope".into(),
            scope.as_os_str().to_owned(),
            "--release-profile".into(),
            profile.as_os_str().to_owned(),
            "--engine-net-version".into(),
            engine.to_string().into(),
            "--byte-order".into(),
            "big".into(),
        ]
    };
    let args_with_profile = |output: &Path, profile: &Path| {
        args_with_profile_and_engine(output, profile, release.engine_network_version)
    };
    let args = |output: &Path| args_with_profile(output, &profile);
    let write_bound = |contents: &str,
                       possession_datagram: usize,
                       bind_digest: bool|
     -> Result<()> {
        let digest: [u8; 32] = if bind_digest {
            Sha256::digest(contents.as_bytes()).into()
        } else {
            [0; 32]
        };
        let sha256 = digest
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        fs::write(
            &scope,
            serde_json::to_vec(&json!({
                "client": "192.0.2.1:5000", "server": "192.0.2.2:17777",
                "capture_epoch_unix_ms": 1000, "datagrams_sha256": sha256,
                "server_build": release.pin.build_id, "pawn_channel": 3, "pawn_actor_guid": 200,
                "open_datagram": OPEN_ROW + 1, "possession_datagram": possession_datagram,
                "last_possessed_datagram": end, "ownership_evidence": "authored controller update",
            }))?,
        )?;
        fs::write(&input, contents)?;
        Ok(())
    };
    let write_capture = |rows: &[Value], possession_datagram, bind_digest| {
        write_bound(&json_lines(rows), possession_datagram, bind_digest)
    };
    write_capture(&rows, POSSESSION_DATAGRAM, true)?;
    let summary = decoder::run_cli_in(args(&output), root.path())?;
    assert_eq!(
        summary,
        json!({
            "mode":"pawn_positions", "positions":2, "selected_bunches":11, "skipped_bunches":9,
        })
    );
    assert_eq!(fs::metadata(&output)?.permissions().mode() & 0o777, 0o600);
    let observations: Vec<Value> = fs::read_to_string(&output)?
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?;
    assert_eq!(
        observations,
        [(11, 500), (21, 1500)].map(|(datagram, ms)| json!({
            "datagram":datagram, "elapsed_ms":ms, "unix_ms":1000 + ms, "move_timestamp":1.5,
            "position_cm":[100.0, -200.0, 50.25],
        }))
    );

    let reject = |name, expected: &str| -> Result<()> {
        let report = root.path().join(name);
        let error = decoder::run_cli_in(args(&report), root.path()).unwrap_err();
        assert!(error.to_string().contains(expected), "{error}");
        assert_eq!(fs::metadata(report)?.len(), 0);
        Ok(())
    };
    write_capture(&rows, POSSESSION_DATAGRAM, false)?;
    reject("wrong-digest.jsonl", "scoped SHA-256")?;
    write_capture(&rows, POSSESSION_DATAGRAM - 1, true)?;
    reject("wrong-possession.jsonl", "possession anchor")?;

    let contents = json_lines(&rows);
    write_bound(
        contents.strip_suffix('\n').unwrap(),
        POSSESSION_DATAGRAM,
        true,
    )?;
    reject(
        "incomplete-final-line.jsonl",
        "incomplete datagram JSONL line",
    )?;

    let mut no_positions = rows.clone();
    no_positions[FIRST_MOVE_ROW] = inbound_row(500, 16383, vec![])?;
    no_positions[EXPLICIT_WALKING_ROW] = inbound_row(1500, 9, vec![])?;
    write_capture(&no_positions, POSSESSION_DATAGRAM, true)?;
    reject("no-walking.jsonl", "no eligible walking position")?;

    let mismatched_profile = root.path().join("mismatched-pawn.toml");
    let profile_contents = fs::read_to_string(&profile)?.replacen(
        "Default__BP_IcarusPlayerCharacterSurvival_C",
        "Default__AuthoredPawn_C",
        1,
    );
    fs::write(&mismatched_profile, profile_contents)?;
    assert_eq!(
        ReleaseProfile::load(&mismatched_profile)?
            .pawn
            .unwrap()
            .archetype[0]
            .path,
        "Default__AuthoredPawn_C"
    );
    write_capture(&rows, POSSESSION_DATAGRAM, true)?;
    let refused = root.path().join("refused-binding.jsonl");
    let binding_error =
        "profile does not bind the scoped build, survival pawn and engine net version";
    let reject_before_output = |args, expected| {
        let error = decoder::run_cli_in(args, root.path()).unwrap_err();
        assert_eq!(error.to_string(), expected);
        assert!(!refused.exists());
    };
    reject_before_output(
        args_with_profile_and_engine(&refused, &profile, release.engine_network_version + 1),
        binding_error,
    );
    reject_before_output(
        args_with_profile(&refused, &mismatched_profile),
        binding_error,
    );

    let original_scope: Value = serde_json::from_slice(&fs::read(&scope)?)?;
    for (field, value, expected) in [
        (
            "server_build",
            json!(release.pin.build_id + 1),
            binding_error,
        ),
        (
            "unexpected_field",
            json!(0),
            "invalid pawn position scope JSON",
        ),
        (
            "datagrams_sha256",
            json!("z".repeat(64)),
            "invalid scope datagram SHA-256",
        ),
        (
            "ownership_evidence",
            json!(" "),
            "invalid peer epoch, pawn lifetime or ownership evidence binding",
        ),
    ] {
        let mut changed_scope = original_scope.clone();
        changed_scope[field] = value;
        fs::write(&scope, serde_json::to_vec(&changed_scope)?)?;
        reject_before_output(args(&refused), expected);
    }

    let mut unfragmented = rows.clone();
    unfragmented[OPEN_ROW] = s2c(100, 16383, vec![opening.clone()])?;
    unfragmented[INITIAL_RESEND_ROW] = s2c(125, 0, vec![opening.clone()])?;
    unfragmented[OPEN_FINAL_ROW] = s2c(200, 1, vec![])?;
    unfragmented[OPEN_RESEND_ROW] = s2c(450, 3, vec![opening.clone()])?;
    write_capture(&unfragmented, POSSESSION_DATAGRAM, true)?;
    let whole_output = root.path().join("whole-open.jsonl");
    assert_eq!(
        decoder::run_cli_in(args(&whole_output), root.path())?,
        summary
    );
    assert_eq!(fs::read(whole_output)?, fs::read(&output)?);

    let earlier_close = |sequence| Bunch {
        header: BunchHeader {
            reliable_sequence_raw: Some(sequence),
            ..close.header.clone()
        },
        ..close.clone()
    };
    let write_reused = |capture: &[Value]| -> Result<()> {
        write_capture(capture, POSSESSION_DATAGRAM, true)?;
        let mut selected: Value = serde_json::from_slice(&fs::read(&scope)?)?;
        selected["open_datagram"] = json!(OPEN_FINAL_ROW + 1);
        fs::write(&scope, serde_json::to_vec(&selected)?)?;
        Ok(())
    };
    let mut reused = unfragmented.clone();
    reused[OPEN_ROW] = s2c(100, 16383, vec![actor_open(204, 1021)?])?;
    reused[INITIAL_RESEND_ROW] = s2c(125, 0, vec![earlier_close(1022)])?;
    reused[OPEN_FINAL_ROW] = s2c(200, 1, vec![opening.clone()])?;
    write_reused(&reused)?;
    let reused_output = root.path().join("reused-channel.jsonl");
    assert_eq!(
        decoder::run_cli_in(args(&reused_output), root.path())?,
        summary
    );
    assert_eq!(fs::read(reused_output)?, fs::read(&output)?);

    // A retransmitted close belongs to the first actor, even after another opens.
    let mut overlapping = reused.clone();
    overlapping[OPEN_ROW] = s2c(
        100,
        16383,
        vec![actor_open(204, 1020)?, earlier_close(1021)],
    )?;
    overlapping[INITIAL_RESEND_ROW] =
        s2c(125, 0, vec![actor_open(206, 1022)?, earlier_close(1021)])?;
    write_reused(&overlapping)?;
    reject(
        "stale-prior-close.jsonl",
        "previous pawn channel lifetime still open",
    )?;

    let mut one_bit = BitWriter::new();
    one_bit.write_bit(false);
    let one_bit = Payload::from_writer(one_bit);
    let mut conflicting = rows.clone();
    conflicting[OPEN_RESEND_ROW] = s2c(
        450,
        3,
        vec![Bunch {
            payload: one_bit.clone(),
            ..open_final.clone()
        }],
    )?;
    write_capture(&conflicting, POSSESSION_DATAGRAM, true)?;
    reject(
        "conflicting-continuation.jsonl",
        "ambiguous pawn channel opening",
    )?;

    let ordinary = |sequence| Bunch {
        header: header(Some(sequence)),
        payload: Payload::from_writer(BitWriter::new()),
    };
    let mut skipped_reliables = rows.clone();
    skipped_reliables[OPEN_RESEND_ROW] = s2c(
        450,
        3,
        vec![
            ordinary(500),
            ordinary(600),
            Bunch {
                payload: one_bit.clone(),
                ..open_final.clone()
            },
        ],
    )?;
    write_capture(&skipped_reliables, POSSESSION_DATAGRAM, true)?;
    reject(
        "missing-reliable.jsonl",
        "pawn channel reliable sequence gap",
    )?;

    let mut malformed = rows.clone();
    for (name, expected, index, ms, seq, bunch) in [
        (
            "bad-whole.jsonl",
            "malformed pawn actor opening",
            OPEN_ROW,
            100,
            16383,
            &opening,
        ),
        (
            "bad-export.jsonl",
            "malformed pawn opening export prefix",
            OPEN_ROW,
            100,
            16383,
            open_initial,
        ),
        (
            "bad-partial.jsonl",
            "malformed pawn actor opening",
            OPEN_FINAL_ROW,
            200,
            1,
            open_final,
        ),
    ] {
        malformed[index] = s2c(
            ms,
            seq,
            vec![Bunch {
                payload: one_bit.clone(),
                ..Bunch::clone(bunch)
            }],
        )?;
        write_capture(&malformed, POSSESSION_DATAGRAM, true)?;
        reject(name, expected)?;
        malformed[index] = rows[index].clone();
    }

    write_capture(&rows, POSSESSION_DATAGRAM, true)?;
    let mut changed_scope: Value = serde_json::from_slice(&fs::read(&scope)?)?;
    changed_scope["pawn_actor_guid"] = json!(202);
    fs::write(&scope, serde_json::to_vec(&changed_scope)?)?;
    reject("wrong-pawn.jsonl", "scoped dynamic actor")?;
    let mut missing_fragment = rows.clone();
    missing_fragment[OPEN_FINAL_ROW] = s2c(200, 1, vec![])?;
    write_capture(&missing_fragment, POSSESSION_DATAGRAM, true)?;
    reject("missing-fragment.jsonl", "possession anchor")?;

    let mut missing_ack = rows.clone();
    missing_ack.remove(ACK_ROW);
    write_capture(&missing_ack, POSSESSION_DATAGRAM, true)?;
    reject("missing-ack.jsonl", "incomplete stateless handshake prefix")?;
    let mut wrong_ack = rows.clone();
    let wrong = LegacyHandshake {
        cookie: [0; 20],
        ..acknowledgement
    };
    wrong_ack[ACK_ROW] = handshake_row("server_to_client", 30, encode(&wrong)?);
    write_capture(&wrong_ack, POSSESSION_DATAGRAM, true)?;
    reject(
        "wrong-ack.jsonl",
        "stateless handshake direction or contents",
    )?;
    let mut wrong_seed = rows.clone();
    wrong_seed[OPEN_ROW] = s2c(100, 450, vec![open_initial.clone()])?;
    write_capture(&wrong_seed, POSSESSION_DATAGRAM, true)?;
    reject("wrong-server-seed.jsonl", "packet sequence gap")?;
    let mut missing_first_client = rows.clone();
    missing_first_client[FIRST_CLIENT_DATA_ROW] = inbound_row(300, 16383, vec![])?;
    write_capture(&missing_first_client, POSSESSION_DATAGRAM, true)?;
    reject("wrong-client-seed.jsonl", "packet sequence gap")?;

    let mut gap = rows.clone();
    gap.remove(RELIABLE_MOVE_ROW);
    write_capture(&gap, POSSESSION_DATAGRAM, true)?;
    reject("packet-gap.jsonl", "packet sequence gap")?;
    let mut repeated_open = rows.clone();
    repeated_open[OPEN_RESEND_ROW] = s2c(450, 3, vec![opening])?;
    write_capture(&repeated_open, POSSESSION_DATAGRAM, true)?;
    reject("repeated-open.jsonl", "ambiguous pawn channel opening")?;
    let mut closed = rows.clone();
    closed[OPEN_RESEND_ROW] = s2c(450, 3, vec![close])?;
    write_capture(&closed, POSSESSION_DATAGRAM, true)?;
    reject(
        "early-close.jsonl",
        "pawn or connection closed during observation",
    )?;

    write_capture(&rows, POSSESSION_DATAGRAM, true)?;
    let fifo = root.path().join("profile.fifo");
    rustix::fs::mkfifoat(rustix::fs::CWD, &fifo, rustix::fs::Mode::RUSR)?;
    let oversized_profile = root.path().join("oversized-profile.toml");
    fs::File::create(&oversized_profile)?.set_len(64 * 1024 + 1)?;
    let refused_profile = root.path().join("refused-profile.jsonl");
    for bad in [&fifo, &oversized_profile] {
        let error =
            decoder::run_cli_in(args_with_profile(&refused_profile, bad), root.path()).unwrap_err();
        assert_eq!(error.to_string(), "invalid pawn position release profile");
        assert!(!refused_profile.exists());
    }
    Ok(())
}

#[test]
fn inbound_controller_and_bound_components_emit_only_framing_metadata() -> Result<()> {
    use icarus_bevy::experimental::rep_rpc::{
        BACKEND_PROXY_FIELD_INDEX_BOUND, BESTIARY_MANAGER_FIELD_INDEX_BOUND,
        PLAYER_DATA_FIELD_INDEX_BOUND,
    };
    let mut unknown = BitWriter::new();
    unknown.write_bit(true); // Invalid field stream, but an unknown target is opaque.
    let bunch = inbound_bunch(
        Some(100),
        vec![
            inbound_block(None, field_payload(182, 183)?),
            inbound_block(Some(16), Payload::from_writer(unknown)),
            inbound_block(
                Some(10),
                field_payload(148, BACKEND_PROXY_FIELD_INDEX_BOUND)?,
            ),
            inbound_block(Some(12), field_payload(26, PLAYER_DATA_FIELD_INDEX_BOUND)?),
            inbound_block(
                Some(14),
                field_payload(7, BESTIARY_MANAGER_FIELD_INDEX_BOUND)?,
            ),
        ],
    )?;
    let (report, rows) = run_inbound_rows(&[inbound_row(9, 10, vec![bunch])?], &inbound_config())?;
    assert_eq!(report["mode"], "inbound_controller_metadata");
    assert_eq!(report["stats"]["bunches_dispatched"], 1);
    assert_eq!(rows.len(), 5);
    for (row, (target, index)) in rows.iter().zip([
        ("BP_IcarusPlayerControllerSurvival_C", Some(182)),
        ("unknown_component", None),
        ("UBackendProxyComponent", Some(148)),
        ("UPlayerDataComponent", Some(26)),
        ("UBestiaryManagerComponent", Some(7)),
    ]) {
        let object = row.as_object().unwrap();
        assert_eq!(object.len(), 6);
        assert!(object.keys().all(|key| {
            [
                "ms",
                "channel",
                "target_class",
                "field_index",
                "bit_length",
                "framing_disposition",
            ]
            .contains(&key.as_str())
        }));
        assert_eq!(row["ms"], 9);
        assert_eq!(row["channel"], 3);
        assert_eq!(row["target_class"], target);
        assert_eq!(row["field_index"], json!(index));
        assert_eq!(
            row["framing_disposition"],
            if index.is_some() {
                "framed"
            } else {
                "unknown_target_opaque"
            }
        );
        assert_eq!(
            row["bit_length"],
            if index.is_some() {
                b"SYNTHETIC_PLAYER_ID".len() * 8
            } else {
                1
            }
        );
    }
    assert!(!json!(rows).to_string().contains("SYNTHETIC_PLAYER_ID"));
    assert!(!report.to_string().contains("SYNTHETIC_PLAYER_ID"));
    Ok(())
}

#[test]
fn inbound_malformed_fields_do_not_publish_prefix_or_contaminate_siblings() -> Result<()> {
    use icarus_bevy::experimental::rep_rpc::{FieldHeader, write_field_header};
    let mut malformed = BitWriter::new();
    write_field_header(
        &mut malformed,
        &FieldHeader {
            index: 124,
            payload: Payload::from_writer(BitWriter::new()),
        },
        183,
    )?;
    malformed.write_bit(true); // Truncated second field header.
    let mut rep_layout = inbound_block(None, field_payload(124, 183)?);
    rep_layout.has_rep_layout = true;
    let bunch = inbound_bunch(
        None,
        vec![
            inbound_block(None, Payload::from_writer(malformed)),
            rep_layout,
            inbound_block(Some(12), field_payload(24, 26)?),
        ],
    )?;
    let mut bad_body = BitWriter::new();
    bad_body.write_bit(true); // Truncated content block header.
    let malformed_body = Bunch {
        header: header(None),
        payload: Payload::from_writer(bad_body),
    };
    let (report, rows) = run_inbound_rows(
        &[
            inbound_row(1, 10, vec![bunch])?,
            inbound_row(2, 11, vec![malformed_body])?,
            json!({"event":"datagram", "direction":"client_to_server", "ms":3, "hex":"00"}),
            inbound_row(4, 12, vec![inbound_actor(None)?])?,
        ],
        &inbound_config(),
    )?;
    assert_eq!(
        rows.iter()
            .map(|row| row["framing_disposition"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [
            "fields_rejected",
            "unsupported_rep_layout",
            "framed",
            "actor_body_rejected",
            "malformed_packet",
            "framed"
        ]
    );
    assert_eq!(report["stats"]["packets_rejected"], 1);
    assert_eq!(rows[2]["field_index"], 24);
    assert_eq!(rows[5]["field_index"], 124);
    Ok(())
}

#[test]
fn inbound_reliable_ordering_drains_bounded_pending_and_drops_duplicates() -> Result<()> {
    let bunch = inbound_actor(Some(100))?;
    let (report, rows) = run_inbound_rows(
        &[
            inbound_row(1, 10, vec![bunch.clone()])?,
            inbound_row(2, 11, vec![inbound_actor(Some(102))?])?,
            inbound_row(3, 12, vec![inbound_actor(Some(102))?])?,
            inbound_row(4, 13, vec![inbound_actor(Some(101))?])?,
            inbound_row(5, 14, vec![bunch])?,
            inbound_row(6, 14, vec![inbound_actor(Some(103))?])?,
        ],
        &inbound_config(),
    )?;
    assert_eq!(report["stats"]["reliable_delivered"], 3);
    assert_eq!(report["stats"]["reliable_queued"], 1);
    assert_eq!(report["stats"]["reliable_duplicates"], 2);
    assert_eq!(report["stats"]["packets_stale_or_duplicate"], 1);
    assert_eq!(report["stats"]["reliable_pending_at_end"], 0);
    assert_eq!(report["stats"]["reliable_pending_bytes_at_end"], 0);
    assert_eq!(
        rows.iter()
            .map(|row| row["ms"].as_u64().unwrap())
            .collect::<Vec<_>>(),
        [1, 4, 2]
    );
    Ok(())
}

fn partial_actor() -> Result<(Bunch, Bunch)> {
    let bunch = inbound_actor(Some(100))?;
    let mut reader = bunch.payload.reader();
    let mut first = BitWriter::new();
    first.write_bits(reader.read_bits(8), 8);
    let mut last = BitWriter::new();
    while reader.remaining() > 0 {
        let bits = reader.remaining().min(32) as u32;
        last.write_bits(reader.read_bits(bits), bits);
    }
    Ok((
        Bunch {
            header: BunchHeader {
                partial: true,
                partial_initial: true,
                ..header(Some(100))
            },
            payload: Payload::from_writer(first),
        },
        Bunch {
            header: BunchHeader {
                partial: true,
                partial_final: true,
                ..header(Some(101))
            },
            payload: Payload::from_writer(last),
        },
    ))
}

#[test]
fn inbound_only_dispatches_successful_bounded_partial_completion() -> Result<()> {
    let (first, last) = partial_actor()?;
    let (report, rows) = run_inbound_rows(
        &[
            inbound_row(1, 10, vec![first])?,
            inbound_row(2, 11, vec![last.clone()])?,
            inbound_row(3, 12, vec![last])?,
        ],
        &inbound_config(),
    )?;
    assert_eq!(report["stats"]["partial_completed"], 1);
    assert_eq!(report["stats"]["bunches_dispatched"], 1);
    assert_eq!(report["stats"]["reliable_duplicates"], 1);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["field_index"], 124);
    assert_eq!(rows[0]["ms"], 2);
    Ok(())
}

#[test]
fn inbound_partial_errors_discard_assembly_before_any_dispatch() -> Result<()> {
    let (first, last) = partial_actor()?;
    let mut non_aligned = first.clone();
    let mut bit = BitWriter::new();
    bit.write_bit(true);
    non_aligned.payload = Payload::from_writer(bit);
    let mut replacement_initial = first.clone();
    replacement_initial.header.reliable_sequence_raw = Some(101);
    let mut final_after_error = last.clone();
    final_after_error.header.reliable_sequence_raw = Some(102);
    for rows in [
        vec![
            inbound_row(1, 10, vec![non_aligned])?,
            inbound_row(2, 11, vec![last.clone()])?,
        ],
        vec![
            inbound_row(1, 10, vec![first.clone()])?,
            inbound_row(2, 11, vec![replacement_initial])?,
            inbound_row(3, 12, vec![final_after_error])?,
        ],
    ] {
        let (report, output) = run_inbound_rows(&rows, &inbound_config())?;
        assert_eq!(report["stats"]["bunches_dispatched"], 0);
        assert_eq!(report["stats"]["partial_completed"], 0);
        assert_eq!(report["stats"]["partial_in_progress_at_end"], false);
        assert!(
            output
                .iter()
                .all(|row| row["framing_disposition"] == "partial_error")
        );
    }
    // Unreliable continuation cannot join a reliable initial.
    let mut unreliable_last = last;
    unreliable_last.header = BunchHeader {
        partial: true,
        partial_final: true,
        ..header(None)
    };
    let (report, output) = run_inbound_rows(
        &[
            inbound_row(1, 10, vec![first])?,
            inbound_row(2, 11, vec![unreliable_last])?,
        ],
        &inbound_config(),
    )?;
    assert_eq!(report["stats"]["bunches_dispatched"], 0);
    assert_eq!(output[0]["framing_disposition"], "partial_error");
    Ok(())
}

#[test]
fn inbound_partial_bytes_and_zero_data_part_counts_are_bounded() -> Result<()> {
    let (first, last) = partial_actor()?;
    let mut config = inbound_config();
    config.limits.max_partial_bytes = 1;
    let (report, rows) = run_inbound_rows(
        &[
            inbound_row(1, 10, vec![first.clone()])?,
            inbound_row(2, 11, vec![last.clone()])?,
        ],
        &config,
    )?;
    assert_eq!(report["stats"]["partial_completed"], 0);
    assert_eq!(report["stats"]["partial_in_progress_at_end"], false);
    assert_eq!(rows[0]["framing_disposition"], "partial_error");

    let middle = Bunch {
        header: BunchHeader {
            partial: true,
            ..header(Some(101))
        },
        payload: Payload::from_writer(BitWriter::new()),
    };
    let mut final_part = last;
    final_part.header.reliable_sequence_raw = Some(103);
    let mut middle2 = middle.clone();
    middle2.header.reliable_sequence_raw = Some(102);
    let mut config = inbound_config();
    config.limits.max_partial_parts = 2;
    let (report, rows) = run_inbound_rows(
        &[
            inbound_row(1, 10, vec![first])?,
            inbound_row(2, 11, vec![middle])?,
            inbound_row(3, 12, vec![middle2])?,
            inbound_row(4, 13, vec![final_part])?,
        ],
        &config,
    )?;
    assert_eq!(report["stats"]["partial_completed"], 0);
    assert_eq!(report["stats"]["bunches_dispatched"], 0);
    assert_eq!(rows[0]["framing_disposition"], "partial_part_limit");
    assert_eq!(rows[1]["framing_disposition"], "partial_error");
    Ok(())
}

#[test]
fn inbound_rejects_exports_must_map_and_client_opens_without_guessing() -> Result<()> {
    let (first, last) = partial_actor()?;
    for flag in 0..3 {
        let mut rejected = inbound_actor(Some(101))?;
        match flag {
            0 => rejected.header.has_package_map_exports = true,
            1 => rejected.header.has_must_be_mapped_guids = true,
            _ => {
                rejected.header.control = true;
                rejected.header.open = true;
            }
        }
        let mut last = last.clone();
        last.header.reliable_sequence_raw = Some(102);
        let (report, rows) = run_inbound_rows(
            &[
                inbound_row(1, 10, vec![first.clone()])?,
                inbound_row(2, 11, vec![rejected])?,
                inbound_row(3, 12, vec![last])?,
            ],
            &inbound_config(),
        )?;
        assert_eq!(report["stats"]["bunches_dispatched"], 0);
        assert_eq!(
            rows[0]["framing_disposition"],
            [
                "unsupported_exports",
                "unsupported_must_map",
                "unsupported_client_open"
            ][flag]
        );
        assert_eq!(rows[1]["framing_disposition"], "partial_error");
    }
    Ok(())
}

#[test]
fn inbound_pending_count_and_byte_limits_apply_before_enqueue() -> Result<()> {
    for limit_bytes in [false, true] {
        let mut config = inbound_config();
        if limit_bytes {
            config.limits.max_pending_reliable_bytes =
                inbound_actor(Some(102))?.payload.bit_len().div_ceil(8);
        } else {
            config.limits.max_pending_reliable = 1;
        }
        let (report, rows) = run_inbound_rows(
            &[
                inbound_row(1, 10, vec![inbound_actor(Some(100))?])?,
                inbound_row(2, 11, vec![inbound_actor(Some(102))?])?,
                inbound_row(3, 12, vec![inbound_actor(Some(103))?])?,
                inbound_row(4, 13, vec![inbound_actor(Some(102))?])?,
            ],
            &config,
        )?;
        assert_eq!(report["stats"]["reliable_queued"], 1);
        assert_eq!(report["stats"]["reliable_rejected"], 1);
        assert_eq!(report["stats"]["reliable_duplicates"], 1);
        assert_eq!(report["stats"]["reliable_pending_at_end"], 1);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1]["framing_disposition"], "reliable_pending_limit");
    }
    Ok(())
}

#[test]
fn inbound_stream_contract_rejects_missing_invalid_and_ambiguous_values() -> Result<()> {
    let valid = inbound_row(1, 10, vec![inbound_actor(None)?])?;
    for (key, bad) in [
        ("event", Value::Null),
        ("direction", Value::Null),
        ("direction", json!("inbound")),
        ("ms", Value::Null),
        ("ms", json!(-1)),
        ("ms", json!(1.5)),
        ("hex", json!("0")),
        ("hex", json!("zz")),
        ("hex", json!("")),
        ("hex", json!("éé")),
    ] {
        let mut row = valid.clone();
        row[key] = bad;
        assert!(
            run_inbound_rows(&[row], &inbound_config()).is_err(),
            "accepted invalid {key}"
        );
    }
    assert!(
        run_inbound_rows(
            &[inbound_row(2, 10, vec![])?, inbound_row(1, 11, vec![])?],
            &inbound_config()
        )
        .is_err()
    );
    let mut opposite = valid.clone();
    opposite["direction"] = json!("server_to_client");
    let (report, rows) = run_inbound_rows(
        &[json!({"event":"reply", "hex":"00"}), opposite, valid],
        &inbound_config(),
    )?;
    assert_eq!(report["stats"]["datagrams"], 1);
    assert_eq!(report["stats"]["skipped_rows"], 2);
    assert_eq!(rows.len(), 1);
    Ok(())
}

#[test]
fn inbound_enforces_file_line_datagram_and_output_bounds() -> Result<()> {
    use icarus_bevy::experimental::release::ReleaseProfile;
    let rows = [
        inbound_row(1, 10, vec![inbound_actor(None)?])?,
        inbound_row(2, 11, vec![inbound_actor(None)?])?,
    ];
    let text = json_lines(&rows);
    for bound in 0..8 {
        let root = tempfile::tempdir()?;
        let work = root.path().join("work");
        fs::create_dir(&work)?;
        let input = work.join("authored.jsonl");
        let output = work.join("metadata.jsonl");
        fs::write(&input, &text)?;
        let mut config = inbound_config();
        match bound {
            0 => config.limits.max_file_bytes = text.len() - 1,
            1 => config.limits.max_line_bytes = rows[0].to_string().len(),
            2 => config.limits.max_lines = 1,
            3 => config.limits.max_datagrams = 1,
            4 => config.limits.max_datagram_bytes = rows[0]["hex"].as_str().unwrap().len() / 2 - 1,
            5 => {
                config.limits.max_total_datagram_bytes = rows[0]["hex"].as_str().unwrap().len() / 2
            }
            6 => config.limits.max_output_rows = 1,
            _ => config.limits.max_output_bytes = 1,
        }
        assert!(
            decoder::run_inbound_metadata(
                &input,
                &output,
                &work,
                &ReleaseProfile::fixture("3.0.32"),
                &config
            )
            .is_err(),
            "bound {bound}"
        );
        if bound == 0 {
            assert!(!output.exists());
        }
        if let Ok(contents) = fs::read_to_string(output) {
            assert!(contents.len() <= config.limits.max_output_bytes);
            assert!(contents.lines().count() <= config.limits.max_output_rows);
            assert!(
                contents
                    .lines()
                    .all(|row| serde_json::from_str::<Value>(row).is_ok())
            );
        }
    }
    // Field and content-block limits reject before publishing a success prefix.
    let payload = field_payload(124, 183)?;
    let mut two = BitWriter::new();
    for _ in 0..2 {
        let mut reader = payload.reader();
        while reader.remaining() > 0 {
            let bits = reader.remaining().min(32) as u32;
            two.write_bits(reader.read_bits(bits), bits);
        }
    }
    let mut config = inbound_config();
    config.limits.max_fields = 1;
    let (_, rows) = run_inbound_rows(
        &[inbound_row(
            1,
            10,
            vec![inbound_bunch(
                None,
                vec![inbound_block(None, Payload::from_writer(two))],
            )?],
        )?],
        &config,
    )?;
    assert_eq!(rows[0]["framing_disposition"], "fields_rejected");
    config.limits.max_blocks = 1;
    let (_, rows) = run_inbound_rows(
        &[inbound_row(
            1,
            10,
            vec![inbound_bunch(
                None,
                vec![
                    inbound_block(None, payload.clone()),
                    inbound_block(None, payload),
                ],
            )?],
        )?],
        &config,
    )?;
    assert_eq!(rows[0]["framing_disposition"], "actor_body_rejected");
    Ok(())
}

fn inbound_cli_args(
    input: &std::path::Path,
    output: &std::path::Path,
    profile: &std::path::Path,
) -> Vec<String> {
    vec![
        "capture_decode".into(),
        input.display().to_string(),
        output.display().to_string(),
        "--inbound-controller-metadata".into(),
        "--release-profile".into(),
        profile.display().to_string(),
        "--controller-channel".into(),
        "3".into(),
        "--engine-net-version".into(),
        "17".into(),
        "--byte-order".into(),
        "little".into(),
        "--backend-proxy-guid".into(),
        "10".into(),
        "--player-data-guid".into(),
        "12".into(),
        "--bestiary-guid".into(),
        "14".into(),
    ]
}

#[test]
fn inbound_cli_validates_all_bindings_before_exclusive_output_creation() -> Result<()> {
    use icarus_bevy::experimental::release::ReleaseProfile;
    let root = tempfile::tempdir()?;
    let work = root.path().join("work");
    fs::create_dir(&work)?;
    let input = work.join("authored.jsonl");
    let output = work.join("metadata.jsonl");
    let profile_path = work.join("release.toml");
    fs::copy(ReleaseProfile::fixture_path("3.0.32"), &profile_path)?;
    fs::write(
        &input,
        json_lines(&[inbound_row(1, 10, vec![inbound_actor(None)?])?]),
    )?;
    let valid = inbound_cli_args(&input, &output, &profile_path);
    for flag in [
        "--release-profile",
        "--controller-channel",
        "--engine-net-version",
        "--byte-order",
        "--backend-proxy-guid",
        "--player-data-guid",
        "--bestiary-guid",
    ] {
        let mut args = valid.clone();
        let index = args.iter().position(|arg| arg == flag).unwrap();
        args.drain(index..index + 2);
        assert!(decoder::run_cli_in(args, &work).is_err(), "missing {flag}");
        assert!(!output.exists());
    }
    for (flag, value) in [
        ("--controller-channel", "0"),
        ("--controller-channel", "32767"),
        ("--engine-net-version", "16"),
        ("--byte-order", "native"),
        ("--backend-proxy-guid", "0"),
        ("--backend-proxy-guid", "1"),
        ("--player-data-guid", "10"),
        ("--bestiary-guid", "12"),
    ] {
        let mut args = valid.clone();
        let index = args.iter().position(|arg| arg == flag).unwrap();
        args[index + 1] = value.into();
        assert!(decoder::run_cli_in(args, &work).is_err(), "invalid {flag}");
        assert!(!output.exists());
    }
    let mut with_values = valid.clone();
    with_values.extend(["--values-channel".into(), "3".into()]);
    assert!(decoder::run_cli_in(with_values, &work).is_err());
    assert!(!output.exists());
    let mut no_mode = valid.clone();
    no_mode.retain(|arg| arg != "--inbound-controller-metadata");
    assert!(decoder::run_cli_in(no_mode, &work).is_err());
    assert!(!output.exists());

    let report = decoder::run_cli_in(valid.clone(), &work)?;
    assert_eq!(report["stats"]["output_rows"], 1);
    let original = fs::read(&output)?;
    assert!(decoder::run_cli_in(valid, &work).is_err());
    assert_eq!(fs::read(&output)?, original);
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(fs::metadata(&output)?.permissions().mode() & 0o777, 0o600);
    Ok(())
}

#[test]
fn inbound_unknown_release_and_invalid_limits_fail_before_output() -> Result<()> {
    use icarus_bevy::experimental::release::ReleaseProfile;
    let root = tempfile::tempdir()?;
    let work = root.path().join("work");
    fs::create_dir(&work)?;
    let input = work.join("empty.jsonl");
    let output = work.join("metadata.jsonl");
    fs::write(&input, "")?;
    let mut profile = ReleaseProfile::fixture("3.0.32");
    profile.pin.build_id += 1;
    assert!(
        decoder::run_inbound_metadata(&input, &output, &work, &profile, &inbound_config()).is_err()
    );
    assert!(!output.exists());
    let qualified = ReleaseProfile::fixture("3.0.32");
    let mut absent = qualified.clone();
    absent.qualifications = None;
    let mut missing = qualified.clone();
    missing.qualifications.as_mut().unwrap().inbound_controller = None;
    let mut engine = qualified.clone();
    engine.engine_network_version += 1;
    let mut game = qualified;
    game.game_network_version += 1;
    for profile in [
        absent,
        missing,
        engine,
        game,
        ReleaseProfile::fixture("3.0.31"),
        ReleaseProfile::fixture("3.0.35"),
        ReleaseProfile::fixture("3.0.36"),
        ReleaseProfile::load(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("config/release.toml"),
        )?,
    ] {
        assert!(
            decoder::run_inbound_metadata(&input, &output, &work, &profile, &inbound_config())
                .is_err()
        );
        assert!(!output.exists());
    }
    // Invalid serialized revisions are refused by the CLI before it creates
    // output, as are incomplete identity/framing bindings.
    let text = fs::read_to_string(ReleaseProfile::fixture_path("3.0.32"))?;
    let profile_path = work.join("release.toml");
    for bad in [
        text.replace("fixed_component_bounds_v1", "future_v2"),
        text.replace(
            "inbound_controller = \"fixed_component_bounds_v1\"",
            "inbound_controller = true",
        ),
        text.replace("engine_network_version = 17", "engine_network_version = 6"),
        text.replace("[qualifications.pin]", "[qualifications.unknown]"),
    ] {
        fs::write(&profile_path, bad)?;
        assert!(
            decoder::run_cli_in(inbound_cli_args(&input, &output, &profile_path), &work).is_err()
        );
        assert!(!output.exists());
    }
    let mut config = inbound_config();
    config.limits.max_partial_bytes += 1;
    assert!(
        decoder::run_inbound_metadata(
            &input,
            &output,
            &work,
            &ReleaseProfile::fixture("3.0.32"),
            &config
        )
        .is_err()
    );
    assert!(!output.exists());
    config = inbound_config();
    config.limits.max_pending_reliable = 0;
    assert!(
        decoder::run_inbound_metadata(
            &input,
            &output,
            &work,
            &ReleaseProfile::fixture("3.0.32"),
            &config
        )
        .is_err()
    );
    assert!(!output.exists());
    Ok(())
}

#[test]
fn capture_cli_defaults_still_run_both_server_to_client_passes() -> Result<()> {
    let root = tempfile::tempdir()?;
    let work = root.path().join("work");
    fs::create_dir(&work)?;
    let input = work.join("authored.jsonl");
    let cli_output = work.join("cli.jsonl");
    let ordinary_output = work.join("ordinary.jsonl");
    fs::write(&input, synthetic_capture()?)?;
    let report = decoder::run_cli_in(
        [
            "capture_decode".to_owned(),
            input.display().to_string(),
            cli_output.display().to_string(),
        ],
        &work,
    )?;
    let expected = decoder::run_in(&input, &ordinary_output, &work)?;
    assert_eq!(report, expected);
    assert_eq!(fs::read(cli_output)?, fs::read(ordinary_output)?);
    assert!(report["passes"]["strict"].is_object());
    assert!(report["passes"]["export_hypothesis"].is_object());
    Ok(())
}

#[test]
fn inbound_stream_rejects_truncated_json_and_duplicate_contract_keys() -> Result<()> {
    use icarus_bevy::experimental::release::ReleaseProfile;
    for text in [
        "{",
        "[]\n",
        "[\"datagram\",\"client_to_server\",1,\"00\"]\n",
        "{\"event\":\"datagram\",\"direction\":\"server_to_client\",\"direction\":\"client_to_server\",\"ms\":1,\"hex\":\"00\"}\n",
        "{\"event\":\"datagram\",\"event\":\"reply\"}\n",
    ] {
        let root = tempfile::tempdir()?;
        let work = root.path().join("work");
        fs::create_dir(&work)?;
        let input = work.join("authored.jsonl");
        let output = work.join("metadata.jsonl");
        fs::write(&input, text)?;
        assert!(
            decoder::run_inbound_metadata(
                &input,
                &output,
                &work,
                &ReleaseProfile::fixture("3.0.32"),
                &inbound_config()
            )
            .is_err()
        );
        assert!(fs::read(output)?.is_empty());
    }
    Ok(())
}

#[test]
fn inbound_output_confines_paths_and_preserves_existing_inputs_and_symlinks() -> Result<()> {
    use icarus_bevy::experimental::release::ReleaseProfile;
    let root = tempfile::tempdir()?;
    let work = root.path().join("work");
    fs::create_dir(&work)?;
    let input = work.join("authored.jsonl");
    let sentinel = b"preserved input";
    fs::write(&input, sentinel)?;
    let outside = root.path().join("outside.jsonl");
    assert!(
        decoder::run_inbound_metadata(
            &input,
            &outside,
            &work,
            &ReleaseProfile::fixture("3.0.32"),
            &inbound_config()
        )
        .is_err()
    );
    assert!(!outside.exists());
    assert!(
        decoder::run_inbound_metadata(
            &input,
            &input,
            &work,
            &ReleaseProfile::fixture("3.0.32"),
            &inbound_config()
        )
        .is_err()
    );
    assert_eq!(fs::read(&input)?, sentinel);
    let output = work.join("metadata.jsonl");
    std::os::unix::fs::symlink(&input, &output)?;
    assert!(
        decoder::run_inbound_metadata(
            &input,
            &output,
            &work,
            &ReleaseProfile::fixture("3.0.32"),
            &inbound_config()
        )
        .is_err()
    );
    assert_eq!(fs::read(&input)?, sentinel);
    assert!(fs::symlink_metadata(output)?.file_type().is_symlink());
    Ok(())
}

#[test]
fn inbound_qualified_profiles_and_explicit_byte_orders_share_only_framing() -> Result<()> {
    use icarus_bevy::experimental::release::ReleaseProfile;
    for profile in [
        ReleaseProfile::fixture("3.0.32"),
        ReleaseProfile::fixture("3.0.34"),
    ] {
        for order in [
            decoder::InboundByteOrder::Little,
            decoder::InboundByteOrder::Big,
        ] {
            let root = tempfile::tempdir()?;
            let work = root.path().join("work");
            fs::create_dir(&work)?;
            let input = work.join("authored.jsonl");
            let output = work.join("metadata.jsonl");
            fs::write(
                &input,
                json_lines(&[inbound_row(1, 10, vec![inbound_actor(None)?])?]),
            )?;
            let mut config = inbound_config();
            config.byte_order = order;
            let report = decoder::run_inbound_metadata(&input, &output, &work, &profile, &config)?;
            assert_eq!(report["stats"]["output_rows"], 1);
        }
    }
    Ok(())
}

/// The inbound path needs only the supplied profile and capture at runtime.
/// Embedding these test inputs lets this test also run under a file-open trace
/// without loading any repository fixture file.
#[test]
fn inbound_explicit_profile_is_self_contained() -> Result<()> {
    use icarus_bevy::experimental::release::ReleaseProfile;
    for text in [
        include_str!("../fixtures/releases/3.0.32.toml"),
        include_str!("../fixtures/releases/3.0.34.toml"),
    ] {
        let profile = ReleaseProfile::parse(text)?;
        let root = tempfile::tempdir()?;
        let input = root.path().join("input.jsonl");
        let output = root.path().join("metadata.jsonl");
        fs::write(
            &input,
            json_lines(&[inbound_row(1, 10, vec![inbound_actor(None)?])?]),
        )?;
        let report = decoder::run_inbound_metadata(
            &input,
            &output,
            root.path(),
            &profile,
            &inbound_config(),
        )?;
        assert_eq!(report["stats"]["output_rows"], 1);
        let row: Value = serde_json::from_str(fs::read_to_string(output)?.trim())?;
        assert_eq!(row["field_index"], 124);
        assert_eq!(row["framing_disposition"], "framed");
    }
    Ok(())
}

#[test]
fn inbound_inline_exports_are_explicitly_rejected_and_other_channels_are_isolated() -> Result<()> {
    use icarus_bevy::experimental::actor_channel::GuidExport;
    let exported = ContentBlock {
        has_rep_layout: false,
        target: BlockTarget::SubObject {
            object: NetGuidRef {
                guid: 1,
                export: Some(GuidExport {
                    no_load: false,
                    path: None,
                    checksum: None,
                    bare_checksum_flag: false,
                }),
            },
            class: SubObjectClass::ClientSent,
        },
        payload: Payload::from_writer(BitWriter::new()),
    };
    let with_export = inbound_bunch(
        None,
        vec![inbound_block(None, field_payload(124, 183)?), exported],
    )?;
    let mut other_channel = inbound_actor(None)?;
    other_channel.header.channel_index = 4;
    other_channel.header.has_package_map_exports = true;
    let (report, rows) = run_inbound_rows(
        &[
            inbound_row(1, 10, vec![with_export])?,
            inbound_row(2, 11, vec![other_channel, inbound_actor(None)?])?,
        ],
        &inbound_config(),
    )?;
    assert_eq!(report["stats"]["other_channel_bunches"], 1);
    assert_eq!(report["stats"]["bunches_dispatched"], 1);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["framing_disposition"], "unsupported_exports");
    assert_eq!(rows[1]["framing_disposition"], "framed");
    Ok(())
}

#[test]
fn inbound_handlers_preserve_partial_and_queued_reliable_state_without_values() -> Result<()> {
    use icarus_bevy::experimental::{
        handshake::initial_request,
        steam_auth::{SteamAuthMessage, encode_datagram},
    };
    for (byte_order, archive_order) in [
        (decoder::InboundByteOrder::Little, ByteOrder::Little),
        (decoder::InboundByteOrder::Big, ByteOrder::Big),
    ] {
        let mut config = inbound_config();
        config.byte_order = byte_order;
        let (first, last) = partial_actor()?;
        // Queue sequence 102 while the partial waits for sequence 101. Handler
        // frames must neither clear that partial nor consume packet sequences.
        let queued = inbound_actor(Some(102))?;
        let connection = [
            inbound_row(1, 10, vec![first])?,
            inbound_row(3, 11, vec![queued])?,
            inbound_row(5, 12, vec![last])?,
        ];
        let handlers = [
            initial_request().to_vec(),
            encode_datagram(
                &SteamAuthMessage::UserData {
                    ticket: "SYNTHETIC_AUTH_SECRET".encode_utf16().collect(),
                    steam_id: 987654321012345678,
                },
                archive_order,
                0,
                0,
            )?,
        ];
        let mut interleaved = vec![connection[0].clone()];
        for (index, frame) in handlers.into_iter().enumerate() {
            let hex: String = frame.iter().map(|byte| format!("{byte:02x}")).collect();
            interleaved.push(json!({"event":"datagram", "direction":"client_to_server",
                "ms":2 + 2 * index, "hex":hex}));
            interleaved.push(connection[index + 1].clone());
        }
        let (baseline, expected_rows) = run_inbound_rows(&connection, &config)?;
        let (report, rows) = run_inbound_rows(&interleaved, &config)?;
        assert_eq!(rows, expected_rows);
        assert_eq!(report["stats"]["stateless_handshakes"], 1);
        assert_eq!(report["stats"]["steam_auth_frames"], 1);
        assert_eq!(report["stats"]["packets_rejected"], 0);
        assert_eq!(report["stats"]["partial_completed"], 1);
        assert_eq!(report["stats"]["reliable_queued"], 1);
        for key in [
            "packets_decoded",
            "packets_stale_or_duplicate",
            "reliable_delivered",
            "reliable_pending_at_end",
            "partial_in_progress_at_end",
            "bunches_dispatched",
        ] {
            assert_eq!(report["stats"][key], baseline["stats"][key], "{key}");
        }
        let serialized = format!("{report}{rows:?}");
        for secret in [
            "SYNTHETIC_AUTH_SECRET",
            "987654321012345678",
            "steam_id",
            "ticket",
        ] {
            assert!(!serialized.contains(secret));
        }
    }
    Ok(())
}

#[test]
fn inbound_malformed_handler_prefixes_are_rejected_and_clear_partial() -> Result<()> {
    for hex in ["01", "02"] {
        let (first, last) = partial_actor()?;
        let (report, rows) = run_inbound_rows(
            &[
                inbound_row(1, 10, vec![first])?,
                json!({"event":"datagram", "direction":"client_to_server", "ms":2, "hex":hex}),
                inbound_row(3, 11, vec![last])?,
            ],
            &inbound_config(),
        )?;
        assert_eq!(report["stats"]["stateless_handshakes"], 0);
        assert_eq!(report["stats"]["steam_auth_frames"], 0);
        assert_eq!(report["stats"]["packets_rejected"], 1);
        assert_eq!(report["stats"]["partial_completed"], 0);
        assert_eq!(rows[0]["framing_disposition"], "malformed_packet");
        assert!(rows[0]["channel"].is_null());
        assert_eq!(rows[1]["framing_disposition"], "partial_error");
    }
    Ok(())
}

#[test]
fn inbound_reliable_partial_survives_unreliable_whole_bunch() -> Result<()> {
    let (first, last) = partial_actor()?;
    let (report, rows) = run_inbound_rows(
        &[
            inbound_row(1, 10, vec![first])?,
            inbound_row(2, 11, vec![inbound_actor(None)?])?,
            inbound_row(3, 12, vec![last])?,
        ],
        &inbound_config(),
    )?;
    assert_eq!(report["stats"]["partial_completed"], 1);
    assert_eq!(report["stats"]["partial_rejected"], 0);
    assert_eq!(report["stats"]["bunches_dispatched"], 2);
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|row| row["field_index"] == 124));
    assert_eq!(rows[0]["ms"], 2);
    assert_eq!(rows[1]["ms"], 3);
    Ok(())
}

#[test]
fn inbound_rejects_tampered_3_0_34_before_creating_output() -> Result<()> {
    use icarus_bevy::experimental::release::ReleaseProfile;
    let root = tempfile::tempdir()?;
    let input = root.path().join("input.jsonl");
    let output = root.path().join("output.jsonl");
    fs::write(&input, "")?;
    let mut tampered_pin = ReleaseProfile::fixture("3.0.34");
    tampered_pin.pin.project_version.push_str("-altered");
    tampered_pin.pin.network_checksum =
        icarus_bevy::experimental::release::network_checksum(&tampered_pin.pin.project_version);
    let mut tampered_bound = ReleaseProfile::fixture("3.0.34");
    tampered_bound
        .class_net_cache
        .bp_icarus_player_controller_survival += 1;
    for profile in [tampered_pin, tampered_bound] {
        assert!(profile.validate().is_err());
        let error = decoder::run_inbound_metadata(
            &input,
            &output,
            root.path(),
            &profile,
            &inbound_config(),
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("capability qualification requires")
        );
        assert!(!output.exists());
    }
    Ok(())
}

#[test]
fn inbound_whole_bunch_limit_has_separate_counter() -> Result<()> {
    let mut config = inbound_config();
    config.limits.max_partial_bytes = 1;
    let (report, rows) =
        run_inbound_rows(&[inbound_row(1, 10, vec![inbound_actor(None)?])?], &config)?;
    assert_eq!(report["stats"]["whole_bunches_rejected"], 1);
    assert_eq!(report["stats"]["partial_rejected"], 0);
    assert_eq!(rows[0]["framing_disposition"], "bunch_byte_limit");
    Ok(())
}
