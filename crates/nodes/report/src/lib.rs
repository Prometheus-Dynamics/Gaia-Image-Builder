//! `gaia.report.build`: the report of one image. What it is made of and
//! where each file came from, which locked sources each owner was built
//! from, and the size and content delta against a previous report.
//!
//! - **Inputs.** The image's name, its layers (each an owner and its
//!   tree, as `gaia.tree.merge` takes them), the image archive, the lock
//!   text, and the store reference of the previous report (empty for none).
//! - **Output.** `report.json` as an artifact of kind `report`. Its fields
//!   are sorted and carry no host paths, so the same inputs give the same
//!   bytes. [`render_text`] lays the same content out for reading.
//! - **Masking.** URLs lose their user and password, query values and
//!   names that say secret are masked. Secrets never reach the output.
//! - **Key.** Image digest, each layer's tree digest and entries, the lock
//!   text and the previous report's reference. A report made again from the
//!   same inputs is a store hit.
//!
//! What it does not do: read the run record that `gaia build` writes, or
//! read the build's own steps. The layers and the image are its inputs.

mod bundle;
mod bundle_check;
mod calibration_bundle;
mod changelog;
mod clip_bundle;
mod collect;
mod delta;
mod firmware;
mod firmware_sbom;
mod flash_manifest;
mod fleet_diff;
mod fleet_html;
mod fleet_matrix;
mod fleet_policy;
mod hardware_proof;
mod masking;
mod mcu_alert_gate;
mod mcu_arch_audit_gate;
mod mcu_budget_diff;
mod mcu_calib_gate;
mod mcu_calib_session_gate;
mod mcu_camera_integrity_gate;
mod mcu_clock_sync_gate;
mod mcu_compute_efficiency_gate;
mod mcu_core_balance_gate;
mod mcu_display_health_gate;
mod mcu_display_subsystem_gate;
mod mcu_dma_contention_gate;
mod mcu_exposure_gate;
mod mcu_fleet_beacons_gate;
mod mcu_fleet_executive_gate;
mod mcu_fleet_manifest;
mod mcu_fleet_peers_gate;
mod mcu_frame_budget_gate;
mod mcu_frame_pacer_gate;
mod mcu_full_fleet_health_gate;
mod mcu_full_node_health_gate;
mod mcu_health_rollup_gate;
mod mcu_image_pack;
mod mcu_latency_gate;
mod mcu_link_health_gate;
mod mcu_max_latency_sla_gate;
mod mcu_media_receipt_gate;
mod mcu_memory_headroom_gate;
mod mcu_node_executive_gate;
mod mcu_nvram_health_gate;
mod mcu_ops_health_gate;
mod mcu_optics_gate;
mod mcu_ota_rollout_gate;
mod mcu_peripherals_health_gate;
mod mcu_power_rails_gate;
mod mcu_quad_stability_gate;
mod mcu_relay_link_gate;
mod mcu_reliability_gate;
mod mcu_stage_profiler_gate;
mod mcu_thermal_power_gate;
mod mcu_vision_budget_gate;
mod mcu_vision_compliance_gate;
mod mcu_vision_pacing_gate;
mod mcu_watchdog_gate;
mod mcu_work_scheduler_gate;
mod model;
mod ota_manifest;
mod proof_archive_ingest;
mod proof_ingest;
mod release;
mod release_diff;
mod release_html;
mod release_verify;
mod render;
mod sbom;
mod sbom_diff;
mod soak_summary;
mod web_bundle;
mod web_partition;

pub use bundle::{
    BUNDLE_FORMAT, BUNDLE_VERSION, FirmwareBundle, FleetImageEntry, FleetTotals, bundle_manifests,
    render_bundle_markdown, report_firmware_bundle,
};
pub use bundle_check::{
    BUNDLE_VERIFY_FORMAT, BUNDLE_VERIFY_VERSION, BundleVerifyReport, VerifiedFleetImage,
    check_firmware_bundle, verify_firmware_bundle,
};
pub use calibration_bundle::{
    CALIBRATION_BIN_BYTES, CALIBRATION_BIN_MAGIC, CALIBRATION_BIN_VERSION,
    CALIBRATION_BUNDLE_FORMAT, CALIBRATION_BUNDLE_VERSION, CALIBRATION_VERIFY_FORMAT,
    CALIBRATION_VERIFY_VERSION, CalibrationBundleManifest, CalibrationFixedPoint, CalibrationSpec,
    CalibrationVerifyReport, DISTORTION_Q24_SCALE, INTRINSICS_Q16_SCALE, build_calibration_bundle,
    check_calibration_bundle, decode_calibration_bin, encode_calibration_bin,
    firmware_calibration_bundle, parse_calibration_spec, quantize_calibration,
    render_calibration_const_rs, verify_calibration_bundle_dir,
};
pub use changelog::{
    CHANGELOG_FORMAT, CHANGELOG_VERSION, ChangelogBenchDelta, ChangelogBloatCrate,
    ChangelogBloatSummary, ChangelogCrateDiff, ChangelogGateSummary, ChangelogInputs,
    ChangelogReport, ChangelogSbomSummary, ChangelogTargetChangeKind, ChangelogTargetDelta,
    assemble_changelog, firmware_changelog, render_changelog_markdown,
};
pub use clip_bundle::{
    CLIP_BUNDLE_FORMAT, CLIP_BUNDLE_VERSION, CLIP_VERIFY_FORMAT, CLIP_VERIFY_VERSION,
    ClipFrameEntry, ClipManifest, ClipVerifyReport, build_clip_manifest, check_clip_bundle,
    firmware_clip_bundle, normalize_fourcc, validate_frame_geometry, verify_clip_bundle_dir,
};
pub use firmware::{
    ElfManifestEntry, FIRMWARE_FORMAT, FIRMWARE_VERSION, FirmwareManifest, FlashMetadata,
    ImageManifestEntry, report_firmware,
};
pub use firmware_sbom::{
    CYCLONEDX_BOM_FORMAT, CYCLONEDX_SPEC_VERSION, CdxComponent, CdxDependency,
    CdxExternalReference, CdxHash, CdxMetadata, CdxProperty, CdxTool, FIRMWARE_SBOM_FORMAT,
    FIRMWARE_SBOM_RELEASE_FILE, FIRMWARE_SBOM_VERIFY_FORMAT, FIRMWARE_SBOM_VERIFY_VERSION,
    FIRMWARE_SBOM_VERSION, FirmwareSbom, FirmwareSbomExtras, FirmwareSbomProvenance,
    FirmwareSbomVerifyReport, SbomVerifyPolicy, build_firmware_sbom, check_sbom, firmware_sbom,
    render_firmware_sbom_markdown, validate_firmware_sbom,
};
pub use flash_manifest::{
    ALLOWED_IMAGE_FORMATS, FLASH_MANIFEST_FILE, FLASH_MANIFEST_FORMAT, FLASH_MANIFEST_VERSION,
    FLASH_VERIFY_FORMAT, FLASH_VERIFY_VERSION, FlashImageEntry, FlashImageHint, FlashManifest,
    FlashManifestVerifyReport, UsbMatch, VerifiedFlashImage, build_flash_manifest_artifact,
    check_flash_manifest, crc32c as flash_crc32c, detect_flash_image_format,
    firmware_flash_manifest, normalize_hex_offset, normalize_image_format,
    verify_flash_manifest_in_tree,
};
pub use fleet_diff::{
    BoardChangeKind, BoardSizeDelta, FLEET_DIFF_FORMAT, FLEET_DIFF_VERSION, FleetMetricDelta,
    FleetSizeDiff, check_fleet_regression, diff_bundles, render_fleet_diff_markdown,
    size_fleet_diff,
};
pub use fleet_html::{
    DigestedJsonSummary, DigestedReleaseVerify, FleetHtmlArtifacts, FleetHtmlInputs,
    FleetProvenanceEntry, build_fleet_html, render_fleet_html, report_fleet_html,
};
pub use fleet_matrix::{
    FLEET_MATRIX_FORMAT, FLEET_MATRIX_VERSION, FleetMatrixBench, FleetMatrixInputs,
    FleetMatrixReport, FleetMatrixTarget, TargetBudgetCap, assemble_fleet_matrix,
    build_fleet_matrix, parse_target_caps, render_fleet_matrix_markdown, report_fleet_matrix,
};
pub use fleet_policy::{
    FLEET_POLICY_FORMAT, FLEET_POLICY_VERSION, FleetPolicyReport, PolicyGateResult,
    PolicyGateStatus, SUPPORTED_GATE_FORMATS, check_fleet_policy, evaluate_fleet_policy,
    evaluate_gate_payloads, render_fleet_policy_markdown,
};
pub use hardware_proof::{
    HARDWARE_PROOF_FORMAT, HARDWARE_PROOF_VERIFY_FORMAT, HARDWARE_PROOF_VERIFY_VERSION,
    HARDWARE_PROOF_VERSION, HardwareProofAnomalies, HardwareProofBenchRow, HardwareProofClip,
    HardwareProofFlashedImage, HardwareProofRawInputs, HardwareProofReport, HardwareProofRepro,
    HardwareProofSoak, HardwareProofVerifyReport, assemble_hardware_proof, check_hardware_proof,
    compute_dossier_sha256, render_hardware_proof_html, render_hardware_proof_markdown,
    report_hardware_proof, verify_hardware_proof,
};
pub use masking::{MASK, is_secret_name, mask_url, mask_value};
pub use mcu_alert_gate::{
    AlertSeverityLevel, MCU_ALERT_GATE_FORMAT, MCU_ALERT_GATE_VERIFY_FORMAT,
    MCU_ALERT_GATE_VERIFY_VERSION, MCU_ALERT_GATE_VERSION, McuActiveAlertEntry, McuAlertCeilings,
    McuAlertGateReport, McuAlertGateVerifyReport, McuAlertRow, check_mcu_alert_gate,
    evaluate_mcu_alert_gate, fmt_alert_mask_hex, reject_alert_forbidden_min_keys,
    render_mcu_alert_gate_markdown, report_mcu_alert_gate, verify_mcu_alert_gate_bytes,
};
pub use mcu_arch_audit_gate::{
    MCU_ARCH_AUDIT_GATE_FORMAT, MCU_ARCH_AUDIT_GATE_VERIFY_FORMAT,
    MCU_ARCH_AUDIT_GATE_VERIFY_VERSION, MCU_ARCH_AUDIT_GATE_VERSION, McuArchAuditGateReport,
    McuArchAuditGateVerifyReceipt, McuArchAuditPolicy, McuArchAuditTargetSummary,
    check_mcu_arch_audit_gate, evaluate_mcu_arch_audit_payload,
    reject_arch_audit_forbidden_min_keys, render_mcu_arch_audit_markdown,
    report_mcu_arch_audit_gate, verify_mcu_arch_audit_gate_report,
};
pub use mcu_budget_diff::{
    MCU_BUDGET_DIFF_FORMAT, MCU_BUDGET_DIFF_VERIFY_FORMAT, MCU_BUDGET_DIFF_VERIFY_VERSION,
    MCU_BUDGET_DIFF_VERSION, McuBudgetDiffCaps, McuBudgetDiffReport, McuBudgetDiffVerifyReport,
    SignedBytesDelta, check_mcu_budget_diff, diff_mcu_image_packs, evaluate_mcu_budget_diff_caps,
    render_mcu_budget_diff_markdown, report_mcu_budget_diff,
};
pub use mcu_calib_gate::{
    DMCA_BLOB_LEN, DMCA_BLOB_MAGIC, DMCA_BLOB_PAYLOAD_LEN, DMCA_BLOB_VERSION,
    DMCA_FLAG_HAS_DISTORTION, DMCA_FLAG_HAS_EXTRINSICS, DmcaCalibrationRecord,
    DmcaCalibrationSource, DmcaCameraExtrinsics, MCU_CALIB_GATE_FORMAT,
    MCU_CALIB_GATE_VERIFY_FORMAT, MCU_CALIB_GATE_VERIFY_VERSION, MCU_CALIB_GATE_VERSION,
    McuCalibGateReport, McuCalibGateVerifyReport, McuCalibThresholds, QUAT_Q15_NORM_SQ_HIGH,
    QUAT_Q15_NORM_SQ_LOW, check_mcu_calib_gate, decode_dmca_v1_blob, dmca_crc32c,
    encode_dmca_v1_blob, evaluate_dmca_calibration_record, evaluate_mcu_calib_gate_json,
    parse_dmca_calibration_json, render_mcu_calib_gate_markdown, report_mcu_calib_gate,
    validate_dmca_record, verify_mcu_calib_gate_bytes,
};
pub use mcu_calib_session_gate::{
    CALIB_GRID_CELLS, CALIB_GRID_MASK_MAX, CALIB_SCALE_MASK_ALL, CALIB_TILT_MASK_ALL,
    MCU_CALIB_SESSION_GATE_FORMAT, MCU_CALIB_SESSION_GATE_VERIFY_FORMAT,
    MCU_CALIB_SESSION_GATE_VERIFY_VERSION, MCU_CALIB_SESSION_GATE_VERSION, McuCalibSessionCeilings,
    McuCalibSessionGateReport, McuCalibSessionGateVerifyReport, McuCalibSessionRow,
    check_mcu_calib_session_gate, compute_coverage_permille, evaluate_mcu_calib_session_gate,
    fmt_dist_x10000_4dp, fmt_focal_x10_1dp, fmt_grid_mask_hex, fmt_reproj_mpx_3dp,
    reject_calib_session_forbidden_min_keys, render_mcu_calib_session_gate_markdown,
    report_mcu_calib_session_gate, verify_mcu_calib_session_gate_bytes,
};
pub use mcu_camera_integrity_gate::{
    CameraIntegrityLastSnapshot, CameraIntegrityWindowCounts, CameraJitterStats,
    MCU_CAMERA_INTEGRITY_GATE_FORMAT, MCU_CAMERA_INTEGRITY_GATE_VERIFY_FORMAT,
    MCU_CAMERA_INTEGRITY_GATE_VERSION, McuCameraIntegrityGateReport,
    McuCameraIntegrityGateVerifyReceipt, McuCameraIntegrityPolicy, McuCameraIntegrityTargetReport,
    check_mcu_camera_integrity_gate, evaluate_mcu_camera_integrity_payload,
    reject_camera_integrity_forbidden_min_keys, render_mcu_camera_integrity_markdown,
    report_mcu_camera_integrity_gate, verify_mcu_camera_integrity_gate_report,
};
pub use mcu_clock_sync_gate::{
    ClockSyncLockState, ClockSyncWindowUs, MCU_CLOCK_SYNC_GATE_FORMAT,
    MCU_CLOCK_SYNC_GATE_VERIFY_FORMAT, MCU_CLOCK_SYNC_GATE_VERIFY_VERSION,
    MCU_CLOCK_SYNC_GATE_VERSION, McuClockSyncCeilings, McuClockSyncGateReport,
    McuClockSyncGateVerifyReport, McuClockSyncRow, check_mcu_clock_sync_gate,
    evaluate_mcu_clock_sync_gate, fmt_abs_ppm_q8_1dp, fmt_drift_ppm_q8_1dp,
    reject_clock_forbidden_min_keys, render_mcu_clock_sync_gate_markdown,
    report_mcu_clock_sync_gate, verify_mcu_clock_sync_gate_bytes,
};
pub use mcu_compute_efficiency_gate::{
    MCU_COMPUTE_EFFICIENCY_GATE_FORMAT, MCU_COMPUTE_EFFICIENCY_GATE_VERIFY_FORMAT,
    MCU_COMPUTE_EFFICIENCY_GATE_VERSION, McuComputeEfficiencyGateReport,
    McuComputeEfficiencyGateVerifyReceipt, McuComputeEfficiencyPolicy,
    McuComputeEfficiencyTargetSummary, check_mcu_compute_efficiency_gate,
    evaluate_mcu_compute_efficiency_payload, reject_compute_efficiency_forbidden_min_keys,
    render_mcu_compute_efficiency_markdown, report_mcu_compute_efficiency_gate,
    verify_mcu_compute_efficiency_gate_report,
};
pub use mcu_core_balance_gate::{
    CoreBalanceCountsRow, CoreBalanceDistRow, CoreBalanceHealthState, MCU_CORE_BALANCE_GATE_FORMAT,
    MCU_CORE_BALANCE_GATE_VERIFY_FORMAT, MCU_CORE_BALANCE_GATE_VERIFY_VERSION,
    MCU_CORE_BALANCE_GATE_VERSION, McuCoreBalanceCeilings, McuCoreBalanceGateReport,
    McuCoreBalanceGateVerifyReport, McuCoreBalanceRow, check_mcu_core_balance_gate,
    evaluate_mcu_core_balance_gate, fmt_core_balance_permille_pct,
    reject_core_balance_forbidden_min_keys, render_mcu_core_balance_gate_markdown,
    report_mcu_core_balance_gate, verify_mcu_core_balance_gate_bytes,
};
pub use mcu_display_health_gate::{
    DisplayDistStats, DisplayHealthCounts, DisplayLastCommit, MCU_DISPLAY_HEALTH_GATE_FORMAT,
    MCU_DISPLAY_HEALTH_GATE_VERIFY_FORMAT, MCU_DISPLAY_HEALTH_GATE_VERSION,
    McuDisplayHealthGateReport, McuDisplayHealthGateVerifyReceipt, McuDisplayHealthPolicy,
    McuDisplayHealthTargetReport, check_mcu_display_health_gate,
    evaluate_mcu_display_health_payload, reject_display_health_forbidden_min_keys,
    render_mcu_display_health_markdown, report_mcu_display_health_gate,
    verify_mcu_display_health_gate_report,
};
pub use mcu_display_subsystem_gate::{
    MCU_DISPLAY_SUBSYSTEM_GATE_FORMAT, MCU_DISPLAY_SUBSYSTEM_GATE_VERIFY_FORMAT,
    MCU_DISPLAY_SUBSYSTEM_GATE_VERSION, McuDisplaySubsystemGateReport,
    McuDisplaySubsystemGateVerifyReceipt, McuDisplaySubsystemPolicy,
    McuDisplaySubsystemTargetSummary, check_mcu_display_subsystem_gate,
    evaluate_mcu_display_subsystem_payload, reject_display_subsystem_forbidden_min_keys,
    render_mcu_display_subsystem_markdown, report_mcu_display_subsystem_gate,
    verify_mcu_display_subsystem_gate_report,
};
pub use mcu_dma_contention_gate::{
    DmaBusHealthState, DmaChannelRow, DmaDistRow, MCU_DMA_CONTENTION_GATE_FORMAT,
    MCU_DMA_CONTENTION_GATE_VERIFY_FORMAT, MCU_DMA_CONTENTION_GATE_VERIFY_VERSION,
    MCU_DMA_CONTENTION_GATE_VERSION, McuDmaContentionCeilings, McuDmaContentionGateReport,
    McuDmaContentionGateVerifyReport, McuDmaContentionRow, check_mcu_dma_contention_gate,
    evaluate_mcu_dma_contention_gate, fmt_dma_permille_pct, reject_dma_forbidden_min_keys,
    render_mcu_dma_contention_gate_markdown, report_mcu_dma_contention_gate,
    verify_mcu_dma_contention_gate_bytes,
};
pub use mcu_exposure_gate::{
    ExposureCounts, ExposureDistWindow, ExposureHealthState, ExposureLastSample,
    MCU_EXPOSURE_GATE_FORMAT, MCU_EXPOSURE_GATE_VERIFY_FORMAT, MCU_EXPOSURE_GATE_VERIFY_VERSION,
    MCU_EXPOSURE_GATE_VERSION, McuExposureCeilings, McuExposureGateReport,
    McuExposureGateVerifyReport, McuExposureRow, check_mcu_exposure_gate,
    evaluate_mcu_exposure_gate, reject_exposure_forbidden_min_keys,
    render_mcu_exposure_gate_markdown, report_mcu_exposure_gate, verify_mcu_exposure_gate_bytes,
};
pub use mcu_fleet_beacons_gate::{
    BEACON_TEMP_NA_X10, FleetBeaconNodeRow, FleetBeaconTempDist, FleetBeaconU64Dist,
    MCU_FLEET_BEACONS_GATE_FORMAT, MCU_FLEET_BEACONS_GATE_VERIFY_FORMAT,
    MCU_FLEET_BEACONS_GATE_VERIFY_VERSION, MCU_FLEET_BEACONS_GATE_VERSION, McuFleetBeaconsCeilings,
    McuFleetBeaconsGateReport, McuFleetBeaconsGateVerifyReport, McuFleetBeaconsRow,
    check_mcu_fleet_beacons_gate, evaluate_mcu_fleet_beacons_gate, fmt_beacon_temp_c_x10,
    fmt_node_hash_hex, reject_fleet_beacons_forbidden_min_keys,
    render_mcu_fleet_beacons_gate_markdown, report_mcu_fleet_beacons_gate,
    verify_mcu_fleet_beacons_gate_bytes,
};
pub use mcu_fleet_executive_gate::{
    FleetExecLatencyDist, FleetExecNodeReport, MCU_FLEET_EXECUTIVE_GATE_FORMAT,
    MCU_FLEET_EXECUTIVE_GATE_VERIFY_FORMAT, MCU_FLEET_EXECUTIVE_GATE_VERSION,
    McuFleetExecutiveGateReport, McuFleetExecutiveGateVerifyReceipt, McuFleetExecutivePolicy,
    McuFleetExecutiveTargetReport, check_mcu_fleet_executive_gate,
    evaluate_mcu_fleet_executive_payload, reject_fleet_executive_forbidden_min_keys,
    render_mcu_fleet_executive_markdown, report_mcu_fleet_executive_gate,
    verify_mcu_fleet_executive_gate_report,
};
pub use mcu_fleet_manifest::{
    MCU_FLEET_MANIFEST_FORMAT, MCU_FLEET_MANIFEST_VERIFY_FORMAT, MCU_FLEET_MANIFEST_VERIFY_VERSION,
    MCU_FLEET_MANIFEST_VERSION, McuFleetLatencyCeilings, McuFleetManifest,
    McuFleetManifestVerifyReport, McuFleetMemoryHeadroom, McuFleetTargetDigests,
    McuFleetTargetEntry, McuFleetTargetInputs, assemble_mcu_fleet_manifest,
    check_mcu_fleet_manifest, is_valid_crc32_hex, is_valid_sha256_hex,
    render_mcu_fleet_manifest_markdown, report_mcu_fleet_manifest, verify_mcu_fleet_manifest_bytes,
};
pub use mcu_fleet_peers_gate::{
    FleetPeerRole, FleetPeersRttWindowUs, FleetPeersTempWindowCx10, MCU_FLEET_PEERS_GATE_FORMAT,
    MCU_FLEET_PEERS_GATE_VERIFY_FORMAT, MCU_FLEET_PEERS_GATE_VERIFY_VERSION,
    MCU_FLEET_PEERS_GATE_VERSION, McuFleetPeerEntry, McuFleetPeersCeilings,
    McuFleetPeersGateReport, McuFleetPeersGateVerifyReport, McuFleetPeersRow,
    check_mcu_fleet_peers_gate, evaluate_mcu_fleet_peers_gate, fmt_fps_x10_1dp,
    reject_fleet_peers_forbidden_min_keys, render_mcu_fleet_peers_gate_markdown,
    report_mcu_fleet_peers_gate, verify_mcu_fleet_peers_gate_bytes,
};
pub use mcu_frame_budget_gate::{
    CAM_FAULT_MASK_ALL, CameraFaultState, FrameBudgetWindowUs, MCU_FRAME_BUDGET_GATE_FORMAT,
    MCU_FRAME_BUDGET_GATE_VERIFY_FORMAT, MCU_FRAME_BUDGET_GATE_VERIFY_VERSION,
    MCU_FRAME_BUDGET_GATE_VERSION, McuFrameBudgetCeilings, McuFrameBudgetGateReport,
    McuFrameBudgetGateVerifyReport, McuFrameBudgetRow, check_mcu_frame_budget_gate,
    compute_overrun_permille, decode_camera_fault_mask, evaluate_mcu_frame_budget_gate,
    fmt_fault_mask_hex, fmt_overrun_permille_1dp, reject_frame_budget_forbidden_min_keys,
    render_mcu_frame_budget_gate_markdown, report_mcu_frame_budget_gate,
    verify_mcu_frame_budget_gate_bytes,
};
pub use mcu_frame_pacer_gate::{
    FramePacerWindowUs, FramePacingVerdict, MCU_FRAME_PACER_GATE_FORMAT,
    MCU_FRAME_PACER_GATE_VERIFY_FORMAT, MCU_FRAME_PACER_GATE_VERIFY_VERSION,
    MCU_FRAME_PACER_GATE_VERSION, McuFramePacerCeilings, McuFramePacerGateReport,
    McuFramePacerGateVerifyReport, McuFramePacerRow, check_mcu_frame_pacer_gate,
    evaluate_mcu_frame_pacer_gate, reject_frame_pacer_forbidden_min_keys,
    render_mcu_frame_pacer_gate_markdown, report_mcu_frame_pacer_gate,
    verify_mcu_frame_pacer_gate_bytes,
};
pub use mcu_full_fleet_health_gate::{
    FULL_FLEET_DOMAINS, MCU_FULL_FLEET_HEALTH_GATE_FORMAT,
    MCU_FULL_FLEET_HEALTH_GATE_VERIFY_FORMAT, MCU_FULL_FLEET_HEALTH_GATE_VERSION,
    McuFullFleetHealthGateReport, McuFullFleetHealthGateVerifyReceipt, McuFullFleetHealthPolicy,
    McuFullFleetHealthTargetSummary, check_mcu_full_fleet_health_gate,
    evaluate_mcu_full_fleet_health_payload, reject_full_fleet_health_forbidden_min_keys,
    render_mcu_full_fleet_health_markdown, report_mcu_full_fleet_health_gate,
    verify_mcu_full_fleet_health_gate_report,
};
pub use mcu_full_node_health_gate::{
    FULL_NODE_DOMAIN_NAMES, FullNodeDomainReport, MCU_FULL_NODE_HEALTH_GATE_FORMAT,
    MCU_FULL_NODE_HEALTH_GATE_VERIFY_FORMAT, MCU_FULL_NODE_HEALTH_GATE_VERIFY_VERSION,
    MCU_FULL_NODE_HEALTH_GATE_VERSION, McuFullNodeHealthGateReport,
    McuFullNodeHealthGateVerifyReceipt, McuFullNodeHealthPolicy, McuFullNodeHealthTargetReport,
    check_mcu_full_node_health_gate, evaluate_mcu_full_node_health_payload,
    reject_full_node_health_forbidden_min_keys, render_mcu_full_node_health_markdown,
    report_mcu_full_node_health_gate, verify_mcu_full_node_health_gate_report,
};
pub use mcu_health_rollup_gate::{
    CANONICAL_SUBSYSTEM_NAMES, MCU_HEALTH_ROLLUP_GATE_FORMAT, MCU_HEALTH_ROLLUP_GATE_VERIFY_FORMAT,
    MCU_HEALTH_ROLLUP_GATE_VERIFY_VERSION, MCU_HEALTH_ROLLUP_GATE_VERSION, McuHealthRollupCeilings,
    McuHealthRollupGateReport, McuHealthRollupGateVerifyReport, McuHealthRollupRow,
    ROLLUP_SUBSYSTEM_COUNT, RollupSubsystemRow, RollupVerdict, check_mcu_health_rollup_gate,
    evaluate_mcu_health_rollup_gate, fmt_rollup_mask_hex, fmt_rollup_permille_pct,
    reject_health_rollup_forbidden_min_keys, render_mcu_health_rollup_gate_markdown,
    report_mcu_health_rollup_gate, verify_mcu_health_rollup_gate_bytes,
};
pub use mcu_image_pack::{
    BudgetHeadroom, MCU_IMAGE_PACK_VERIFY_FORMAT, MCU_IMAGE_PACK_VERIFY_VERSION,
    MCU_OTA_BUNDLE_FORMAT, MCU_OTA_BUNDLE_VERSION, McuElfArtifactSummary, McuImagePackOptions,
    McuImagePackVerifyReport, McuOtaBundleManifest, McuSymbolHygieneSummary, McuWebAssetMode,
    McuWebBundleSummary, check_mcu_image_pack, evaluate_mcu_image_pack, firmware_mcu_image_pack,
    render_mcu_ota_bundle_markdown, verify_mcu_image_pack_dir,
};
pub use mcu_latency_gate::{
    MCU_LATENCY_GATE_FORMAT, MCU_LATENCY_GATE_VERIFY_FORMAT, MCU_LATENCY_GATE_VERIFY_VERSION,
    MCU_LATENCY_GATE_VERSION, McuLatencyCeilings, McuLatencyGateReport, McuLatencyGateVerifyReport,
    McuLatencyRow, check_mcu_latency_gate, compute_spike_ratio_x100, evaluate_mcu_latency_gate,
    reject_forbidden_min_keys, render_mcu_latency_gate_markdown, report_mcu_latency_gate,
    verify_mcu_latency_gate_bytes,
};
pub use mcu_link_health_gate::{
    LinkRttStatsUs, LinkTransport, MCU_LINK_HEALTH_GATE_FORMAT, MCU_LINK_HEALTH_GATE_VERIFY_FORMAT,
    MCU_LINK_HEALTH_GATE_VERIFY_VERSION, MCU_LINK_HEALTH_GATE_VERSION, McuLinkHealthCeilings,
    McuLinkHealthGateReport, McuLinkHealthGateVerifyReport, McuLinkHealthRow,
    check_mcu_link_health_gate, evaluate_mcu_link_health_gate, fmt_rtt_compact,
    reject_link_forbidden_min_keys, render_mcu_link_health_gate_markdown,
    report_mcu_link_health_gate, verify_mcu_link_health_gate_bytes,
};
pub use mcu_max_latency_sla_gate::{
    LatencySlaActionState, LatencySlaStageRow, LatencySlaVerdictState,
    MCU_MAX_LATENCY_SLA_GATE_FORMAT, MCU_MAX_LATENCY_SLA_GATE_VERIFY_FORMAT,
    MCU_MAX_LATENCY_SLA_GATE_VERIFY_VERSION, MCU_MAX_LATENCY_SLA_GATE_VERSION,
    McuMaxLatencySlaCeilings, McuMaxLatencySlaGateReport, McuMaxLatencySlaGateVerifyReport,
    McuMaxLatencySlaRow, check_mcu_max_latency_sla_gate, evaluate_mcu_max_latency_sla_gate,
    reject_sla_forbidden_min_keys, render_mcu_max_latency_sla_gate_markdown,
    report_mcu_max_latency_sla_gate, verify_mcu_max_latency_sla_gate_bytes,
};
pub use mcu_media_receipt_gate::{
    MCU_MEDIA_RECEIPT_GATE_FORMAT, MCU_MEDIA_RECEIPT_GATE_VERIFY_FORMAT,
    MCU_MEDIA_RECEIPT_GATE_VERSION, McuMediaReceiptGateReport, McuMediaReceiptGateVerifyReceipt,
    McuMediaReceiptPolicy, McuMediaReceiptTargetReport, MediaStageEntryReport, MediaStagesReport,
    check_mcu_media_receipt_gate, evaluate_mcu_media_receipt_payload,
    reject_media_receipt_forbidden_min_keys, render_mcu_media_receipt_markdown,
    report_mcu_media_receipt_gate, verify_mcu_media_receipt_gate_report,
};
pub use mcu_memory_headroom_gate::{
    MCU_MEMORY_HEADROOM_GATE_FORMAT, MCU_MEMORY_HEADROOM_GATE_VERIFY_FORMAT,
    MCU_MEMORY_HEADROOM_GATE_VERIFY_VERSION, MCU_MEMORY_HEADROOM_GATE_VERSION,
    McuMemoryHeadroomCeilings, McuMemoryHeadroomGateReport, McuMemoryHeadroomGateVerifyReport,
    McuMemoryHeadroomRow, MemoryCoreStack, MemoryHealthState, MemoryHeapRegion, MemoryStackSummary,
    MemoryUsageWindow, check_mcu_memory_headroom_gate, evaluate_mcu_memory_headroom_gate,
    reject_memory_headroom_forbidden_min_keys, render_mcu_memory_headroom_gate_markdown,
    report_mcu_memory_headroom_gate, verify_mcu_memory_headroom_gate_bytes,
};
pub use mcu_node_executive_gate::{
    ExecutiveDomainEntryReport, ExecutiveDomainsReport, MCU_NODE_EXECUTIVE_GATE_FORMAT,
    MCU_NODE_EXECUTIVE_GATE_VERIFY_FORMAT, MCU_NODE_EXECUTIVE_GATE_VERSION,
    McuNodeExecutiveGateReport, McuNodeExecutiveGateVerifyReceipt, McuNodeExecutivePolicy,
    McuNodeExecutiveTargetReport, check_mcu_node_executive_gate,
    evaluate_mcu_node_executive_payload, reject_node_executive_forbidden_min_keys,
    render_mcu_node_executive_markdown, report_mcu_node_executive_gate,
    verify_mcu_node_executive_gate_report,
};
pub use mcu_nvram_health_gate::{
    MCU_NVRAM_HEALTH_GATE_FORMAT, MCU_NVRAM_HEALTH_GATE_VERIFY_FORMAT,
    MCU_NVRAM_HEALTH_GATE_VERIFY_VERSION, MCU_NVRAM_HEALTH_GATE_VERSION, McuNvramHealthCeilings,
    McuNvramHealthGateReport, McuNvramHealthGateVerifyReport, McuNvramHealthRow,
    check_mcu_nvram_health_gate, compute_occupancy_permille, evaluate_mcu_nvram_health_gate,
    fmt_occupancy_permille_1dp, reject_nvram_health_forbidden_min_keys,
    render_mcu_nvram_health_gate_markdown, report_mcu_nvram_health_gate,
    verify_mcu_nvram_health_gate_bytes,
};
pub use mcu_ops_health_gate::{
    MCU_OPS_HEALTH_GATE_FORMAT, MCU_OPS_HEALTH_GATE_VERIFY_FORMAT,
    MCU_OPS_HEALTH_GATE_VERIFY_VERSION, MCU_OPS_HEALTH_GATE_VERSION, McuOpsHealthGateReport,
    McuOpsHealthGateVerifyReceipt, McuOpsHealthPolicy, McuOpsHealthTargetReport,
    OPS_HEALTH_MONITOR_NAMES, OpsHealthMonitorReport, check_mcu_ops_health_gate,
    evaluate_mcu_ops_health_payload, reject_ops_health_forbidden_min_keys,
    render_mcu_ops_health_markdown, report_mcu_ops_health_gate, verify_mcu_ops_health_gate_report,
};
pub use mcu_optics_gate::{
    FocusSharpnessStatsX100, MCU_OPTICS_GATE_FORMAT, MCU_OPTICS_GATE_VERIFY_FORMAT,
    MCU_OPTICS_GATE_VERIFY_VERSION, MCU_OPTICS_GATE_VERSION, McuOpticsCeilings,
    McuOpticsGateReport, McuOpticsGateVerifyReport, McuOpticsRow, OPTICS_CCT_CEILING_KELVIN,
    OPTICS_CCT_FLOOR_KELVIN, OPTICS_GAIN_Q8_HW_CEILING, OpticsAeTelemetry, OpticsAwbTelemetry,
    OpticsFocusTelemetry, check_mcu_optics_gate, evaluate_mcu_optics_gate, fmt_gain_q8_2dp,
    fmt_permille_1dp, fmt_x100_2dp, reject_optics_forbidden_min_keys,
    render_mcu_optics_gate_markdown, report_mcu_optics_gate, verify_mcu_optics_gate_bytes,
};
pub use mcu_ota_rollout_gate::{
    MCU_OTA_ROLLOUT_GATE_FORMAT, MCU_OTA_ROLLOUT_GATE_VERIFY_FORMAT,
    MCU_OTA_ROLLOUT_GATE_VERIFY_VERSION, MCU_OTA_ROLLOUT_GATE_VERSION, McuOtaRolloutCeilings,
    McuOtaRolloutGateReport, McuOtaRolloutGateVerifyReport, McuOtaRolloutRow, OtaRollbackReason,
    OtaRolloutPhase, OtaSlotState, check_mcu_ota_rollout_gate, evaluate_mcu_ota_rollout_gate,
    normalize_staged_crc32c, reject_ota_rollout_forbidden_min_keys,
    render_mcu_ota_rollout_gate_markdown, report_mcu_ota_rollout_gate,
    verify_mcu_ota_rollout_gate_bytes,
};
pub use mcu_peripherals_health_gate::{
    MCU_PERIPHERALS_HEALTH_GATE_FORMAT, MCU_PERIPHERALS_HEALTH_GATE_VERIFY_FORMAT,
    MCU_PERIPHERALS_HEALTH_GATE_VERIFY_VERSION, MCU_PERIPHERALS_HEALTH_GATE_VERSION,
    McuPeripheralsHealthGateReport, McuPeripheralsHealthGateVerifyReceipt,
    McuPeripheralsHealthPolicy, McuPeripheralsHealthTargetReport, PERIPHERALS_MONITOR_NAMES,
    PeripheralsMonitorReport, check_mcu_peripherals_health_gate,
    evaluate_mcu_peripherals_health_payload, reject_peripherals_health_forbidden_min_keys,
    render_mcu_peripherals_health_markdown, report_mcu_peripherals_health_gate,
    verify_mcu_peripherals_health_gate_report,
};
pub use mcu_power_rails_gate::{
    MCU_POWER_RAILS_GATE_FORMAT, MCU_POWER_RAILS_GATE_VERIFY_FORMAT,
    MCU_POWER_RAILS_GATE_VERIFY_VERSION, MCU_POWER_RAILS_GATE_VERSION, McuPowerRailEntry,
    McuPowerRailsCeilings, McuPowerRailsGateReport, McuPowerRailsGateVerifyReport,
    McuPowerRailsRow, PowerRailHealth, PowerRailWindowMw, check_mcu_power_rails_gate,
    compute_poe_utilization_permille, evaluate_mcu_power_rails_gate, fmt_poe_permille_1dp,
    fmt_rail_mask_hex, reject_power_rails_forbidden_min_keys, render_mcu_power_rails_gate_markdown,
    report_mcu_power_rails_gate, verify_mcu_power_rails_gate_bytes,
};
pub use mcu_quad_stability_gate::{
    MCU_QUAD_STABILITY_GATE_FORMAT, MCU_QUAD_STABILITY_GATE_VERIFY_FORMAT,
    MCU_QUAD_STABILITY_GATE_VERIFY_VERSION, MCU_QUAD_STABILITY_GATE_VERSION,
    McuQuadStabilityCeilings, McuQuadStabilityGateReport, McuQuadStabilityGateVerifyReport,
    McuQuadStabilityRow, QuadJitterStatsMpx, QuadSkewStatsPctX100, check_mcu_quad_stability_gate,
    evaluate_mcu_quad_stability_gate, fmt_mpx_2dp, fmt_pct_x100_2dp,
    reject_quad_forbidden_min_keys, render_mcu_quad_stability_gate_markdown,
    report_mcu_quad_stability_gate, verify_mcu_quad_stability_gate_bytes,
};
pub use mcu_relay_link_gate::{
    MCU_RELAY_LINK_GATE_FORMAT, MCU_RELAY_LINK_GATE_VERIFY_FORMAT, MCU_RELAY_LINK_GATE_VERSION,
    McuRelayLinkGateReport, McuRelayLinkGateVerifyReceipt, McuRelayLinkPolicy,
    McuRelayLinkTargetReport, RelayLinkLatencyStats, RelayLinkLifetimeCounts, RelayLinkSinkRow,
    check_mcu_relay_link_gate, evaluate_mcu_relay_link_payload,
    reject_relay_link_forbidden_min_keys, render_mcu_relay_link_markdown,
    report_mcu_relay_link_gate, verify_mcu_relay_link_gate_report,
};
pub use mcu_reliability_gate::{
    MCU_RELIABILITY_GATE_FORMAT, MCU_RELIABILITY_GATE_VERIFY_FORMAT,
    MCU_RELIABILITY_GATE_VERIFY_VERSION, MCU_RELIABILITY_GATE_VERSION, McuReliabilityGateReport,
    McuReliabilityGateVerifyReceipt, McuReliabilityPolicy, McuReliabilityTargetReport,
    RELIABILITY_MONITOR_NAMES, ReliabilityMonitorReport, check_mcu_reliability_gate,
    evaluate_mcu_reliability_payload, reject_reliability_forbidden_min_keys,
    render_mcu_reliability_markdown, report_mcu_reliability_gate,
    verify_mcu_reliability_gate_report,
};
pub use mcu_stage_profiler_gate::{
    MCU_STAGE_PROFILER_GATE_FORMAT, MCU_STAGE_PROFILER_GATE_VERIFY_FORMAT,
    MCU_STAGE_PROFILER_GATE_VERIFY_VERSION, MCU_STAGE_PROFILER_GATE_VERSION, McuStageProfileEntry,
    McuStageProfilerCeilings, McuStageProfilerGateReport, McuStageProfilerGateVerifyReport,
    McuStageProfilerRow, McuWorstFrameProfile, StageProfilerWindowUs, WorstFrameStageSample,
    check_mcu_stage_profiler_gate, evaluate_mcu_stage_profiler_gate, fmt_share_permille_pct,
    reject_stage_profiler_forbidden_min_keys, render_mcu_stage_profiler_gate_markdown,
    report_mcu_stage_profiler_gate, verify_mcu_stage_profiler_gate_bytes,
};
pub use mcu_thermal_power_gate::{
    MCU_THERMAL_POWER_GATE_FORMAT, MCU_THERMAL_POWER_GATE_VERIFY_FORMAT,
    MCU_THERMAL_POWER_GATE_VERIFY_VERSION, MCU_THERMAL_POWER_GATE_VERSION, McuThermalPowerCeilings,
    McuThermalPowerGateReport, McuThermalPowerGateVerifyReport, McuThermalPowerRow,
    ThermalPowerWindowMw, ThermalTempWindowCx10, ThermalZone, check_mcu_thermal_power_gate,
    compute_throttle_permille, evaluate_mcu_thermal_power_gate, fmt_temp_c_x10_1dp,
    fmt_throttle_permille_1dp, reject_thermal_power_forbidden_min_keys,
    render_mcu_thermal_power_gate_markdown, report_mcu_thermal_power_gate,
    verify_mcu_thermal_power_gate_bytes,
};
pub use mcu_vision_budget_gate::{
    CANONICAL_VISION_BUDGET_STAGES, MCU_VISION_BUDGET_GATE_FORMAT,
    MCU_VISION_BUDGET_GATE_VERIFY_FORMAT, MCU_VISION_BUDGET_GATE_VERIFY_VERSION,
    MCU_VISION_BUDGET_GATE_VERSION, McuVisionBudgetCeilings, McuVisionBudgetGateReport,
    McuVisionBudgetGateVerifyReport, McuVisionBudgetTargetRow, VISION_BUDGET_STAGE_COUNT,
    VisionBudgetCounters, VisionBudgetDistWindow, VisionBudgetLastFrame, VisionBudgetStage,
    VisionBudgetStages, VisionBudgetVerdict, check_mcu_vision_budget_gate,
    evaluate_mcu_vision_budget_gate, fmt_vision_budget_permille_pct,
    reject_vision_budget_forbidden_min_keys, render_mcu_vision_budget_gate_markdown,
    report_mcu_vision_budget_gate, util_permille_u64, verify_mcu_vision_budget_gate_bytes,
};
pub use mcu_vision_compliance_gate::{
    CANONICAL_VISION_CHECK_NAMES, MCU_VISION_COMPLIANCE_GATE_FORMAT,
    MCU_VISION_COMPLIANCE_GATE_VERIFY_FORMAT, MCU_VISION_COMPLIANCE_GATE_VERIFY_VERSION,
    MCU_VISION_COMPLIANCE_GATE_VERSION, McuVisionComplianceCeilings, McuVisionComplianceGateReport,
    McuVisionComplianceGateVerifyReport, McuVisionComplianceRow, VISION_COMPLIANCE_CHECK_COUNT,
    VISION_COMPLIANCE_FULL_MASK, VisionComplianceCheckRow, VisionComplianceVerdict,
    check_mcu_vision_compliance_gate, evaluate_mcu_vision_compliance_gate, fmt_vision_mask_hex,
    fmt_vision_permille_pct, reject_vision_compliance_forbidden_min_keys,
    render_mcu_vision_compliance_gate_markdown, report_mcu_vision_compliance_gate,
    verify_mcu_vision_compliance_gate_bytes,
};
pub use mcu_vision_pacing_gate::{
    MCU_VISION_PACING_GATE_FORMAT, MCU_VISION_PACING_GATE_VERIFY_FORMAT,
    MCU_VISION_PACING_GATE_VERSION, McuVisionPacingGateReport, McuVisionPacingGateVerifyReceipt,
    McuVisionPacingPolicy, McuVisionPacingTargetSummary, check_mcu_vision_pacing_gate,
    evaluate_mcu_vision_pacing_payload, reject_vision_pacing_forbidden_min_keys,
    render_mcu_vision_pacing_markdown, report_mcu_vision_pacing_gate,
    verify_mcu_vision_pacing_gate_report,
};
pub use mcu_watchdog_gate::{
    MCU_WATCHDOG_GATE_FORMAT, MCU_WATCHDOG_GATE_VERIFY_FORMAT, MCU_WATCHDOG_GATE_VERIFY_VERSION,
    MCU_WATCHDOG_GATE_VERSION, McuWatchdogCeilings, McuWatchdogGateReport,
    McuWatchdogGateVerifyReport, McuWatchdogTargetRow, McuWatchdogTaskRow, WatchdogGapWindowMs,
    check_mcu_watchdog_gate, compute_watchdog_utilization_permille, evaluate_mcu_watchdog_gate,
    fmt_hung_mask_hex, fmt_watchdog_utilization_1dp, reject_watchdog_forbidden_min_keys,
    render_mcu_watchdog_gate_markdown, report_mcu_watchdog_gate, verify_mcu_watchdog_gate_bytes,
};
pub use mcu_work_scheduler_gate::{
    MCU_WORK_SCHEDULER_GATE_FORMAT, MCU_WORK_SCHEDULER_GATE_VERIFY_FORMAT,
    MCU_WORK_SCHEDULER_GATE_VERIFY_VERSION, MCU_WORK_SCHEDULER_GATE_VERSION,
    McuWorkSchedulerCeilings, McuWorkSchedulerGateReport, McuWorkSchedulerGateVerifyReport,
    McuWorkSchedulerRow, WorkDistWindow, WorkJobRow, WorkSchedulerHealth,
    check_mcu_work_scheduler_gate, evaluate_mcu_work_scheduler_gate,
    reject_work_scheduler_forbidden_min_keys, render_mcu_work_scheduler_gate_markdown,
    report_mcu_work_scheduler_gate, verify_mcu_work_scheduler_gate_bytes,
};
pub use model::{
    ComponentRecord, Delta, FORMAT, FileChange, FileRecord, OwnerChange, Report, SourceChange,
    SourceRecord, VERSION,
};
pub use ota_manifest::{
    OTA_CATALOG_FILE, OTA_CATALOG_FORMAT, OTA_CATALOG_VERIFY_FORMAT, OTA_CATALOG_VERIFY_VERSION,
    OTA_CATALOG_VERSION, OtaCatalog, OtaCatalogEntry, OtaCatalogHint, OtaCatalogOfw1,
    OtaCatalogVerifyReport, VerifiedOtaCatalogEntry, build_ota_manifest_artifact,
    check_ota_manifest, firmware_ota_manifest, verify_ota_manifest_in_tree,
};
pub use proof_archive_ingest::{
    build_ustar_archive, firmware_proof_archive_ingest, ingest_proof_archive_bytes,
    parse_ustar_archive,
};
pub use proof_ingest::{
    IngestedProofBundle, firmware_proof_ingest, ingest_proof_bundle_dir, ingest_proof_bundle_files,
};
pub use release::{
    BLOAT_DIFF_RELEASE_FILE, BLOAT_DIFF_SVG_RELEASE_FILE, CLIP_MANIFEST_RELEASE_FILE,
    ELF_REPRO_RELEASE_FILE, ELF_STRINGS_AUDIT_RELEASE_FILE, IMAGE_INSPECT_RELEASE_FILE,
    IMAGE_INSPECT_SVG_RELEASE_FILE, MEMORY_BUDGET_RELEASE_FILE, MEMORY_BUDGET_SVG_RELEASE_FILE,
    ReleaseExtras, STACK_BUDGET_RELEASE_FILE, STACK_BUDGET_SVG_RELEASE_FILE,
    SYMBOL_AUDIT_RELEASE_FILE, WEB_BUNDLE_MANIFEST_RELEASE_FILE, build_firmware_release,
    build_firmware_release_full, build_firmware_release_with_extras,
    build_firmware_release_with_flash, build_firmware_release_with_section_map,
    report_firmware_release,
};
pub use release_diff::{
    RELEASE_DIFF_FORMAT, RELEASE_DIFF_VERSION, ReleaseDiffReport, ReleaseFileChange,
    ReleaseOtaDeltaSummary, SbomPresenceChange, SectionMapCrateDelta, diff_release_dirs,
    diff_release_dirs_with_deltas, render_release_diff_markdown, report_release_diff,
};
pub use release_html::{
    ReleaseHtmlInputs, escape_html, render_release_html, report_release_html, sanitize_inline_svg,
};
pub use release_verify::{
    RELEASE_VERIFY_FORMAT, RELEASE_VERIFY_VERSION, ReleaseVerifyReport, VerifiedReleaseFile,
    check_release_verify, verify_release_dir,
};
pub use render::render_text;
pub use sbom::{
    CargoSbom, PackageSourceKind, SBOM_FORMAT, SBOM_VERSION, SbomCounts, SbomPackage,
    parse_cargo_lock, render_sbom_markdown, report_cargo_sbom,
};
pub use sbom_diff::{
    CargoSbomDiff, SBOM_DIFF_FORMAT, SBOM_DIFF_VERSION, SbomPackageRef, SbomVersionChange,
    check_sbom_policy, diff_sboms, render_sbom_diff_markdown, report_sbom_diff,
};
pub use soak_summary::{
    SOAK_SUMMARY_FORMAT, SOAK_SUMMARY_VERSION, SoakBoardSummary, SoakFaultCounts,
    SoakSummaryReport, firmware_soak_summary, render_soak_summary_markdown,
    verify_soak_capture_dir,
};
pub use web_bundle::{
    WEB_BUNDLE_FORMAT, WEB_BUNDLE_VERIFY_FORMAT, WEB_BUNDLE_VERIFY_VERSION, WEB_BUNDLE_VERSION,
    WebAssetRecord, WebBundleManifest, WebBundleOptions, WebBundleVerifyReport,
    build_web_bundle_from_dir, build_web_bundle_with_options, canonical_mime_type,
    check_web_bundle, firmware_web_bundle, is_immutable_route, render_web_bundle_index_rs,
    strong_etag_from_sha256, validate_web_bundle_manifest, verify_web_bundle_bytes,
    verify_web_bundle_dir,
};
pub use web_partition::{
    WEB_PARTITION_ENTRY_LEN, WEB_PARTITION_GZIP, WEB_PARTITION_HEADER_LEN, WEB_PARTITION_IMMUTABLE,
    WEB_PARTITION_MAGIC, WEB_PARTITION_NO_FALLBACK, WebPartitionEntry, firmware_web_partition,
    read_web_partition, render_web_partition,
};

use daedalus::prelude::*;
use daedalus_cpu_author::FanIn;
use gaia_lock::Lock;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_store::{Kind, ObjectRef};
use gaia_types::Layer;
use gaia_types::{Artifact, ArtifactKind};
use std::path::Path;

const NAME: &str = "gaia.report.build";

/// The report of one image, from its layers, the image archive, the lock
/// and the previous report (`""` when there is none).
#[node(
    id = "gaia.report.build",
    inputs(store, name, layers, image, lock, previous),
    outputs(report)
)]
pub fn report_build(
    store: &str,
    name: &str,
    layers: FanIn<'_, Layer>,
    image: Artifact,
    lock: &str,
    previous: &str,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let layers: Vec<Layer> = layers.iter().map(|layer| (*layer).clone()).collect();
    report_layers(store, name, &layers, &image, lock, previous, cx)
}

/// The nodes, for a registry.
pub const NODES: [&NodeRecord; 123] = [
    &REPORT_BUILD_NODE,
    &firmware::REPORT_FIRMWARE_NODE,
    &firmware_sbom::FIRMWARE_SBOM_NODE,
    &firmware_sbom::CHECK_SBOM_NODE,
    &flash_manifest::FIRMWARE_FLASH_MANIFEST_NODE,
    &flash_manifest::CHECK_FLASH_MANIFEST_NODE,
    &ota_manifest::FIRMWARE_OTA_MANIFEST_NODE,
    &ota_manifest::CHECK_OTA_MANIFEST_NODE,
    &proof_archive_ingest::FIRMWARE_PROOF_ARCHIVE_INGEST_NODE,
    &proof_ingest::FIRMWARE_PROOF_INGEST_NODE,
    &changelog::FIRMWARE_CHANGELOG_NODE,
    &calibration_bundle::FIRMWARE_CALIBRATION_BUNDLE_NODE,
    &calibration_bundle::CHECK_CALIBRATION_BUNDLE_NODE,
    &clip_bundle::FIRMWARE_CLIP_BUNDLE_NODE,
    &clip_bundle::CHECK_CLIP_BUNDLE_NODE,
    &bundle::REPORT_FIRMWARE_BUNDLE_NODE,
    &bundle_check::CHECK_FIRMWARE_BUNDLE_NODE,
    &release::REPORT_FIRMWARE_RELEASE_NODE,
    &release_diff::REPORT_RELEASE_DIFF_NODE,
    &release_html::REPORT_RELEASE_HTML_NODE,
    &release_verify::CHECK_RELEASE_VERIFY_NODE,
    &fleet_diff::SIZE_FLEET_DIFF_NODE,
    &fleet_html::REPORT_FLEET_HTML_NODE,
    &fleet_matrix::REPORT_FLEET_MATRIX_NODE,
    &fleet_policy::CHECK_FLEET_POLICY_NODE,
    &hardware_proof::REPORT_HARDWARE_PROOF_NODE,
    &hardware_proof::CHECK_HARDWARE_PROOF_NODE,
    &mcu_alert_gate::REPORT_MCU_ALERT_GATE_NODE,
    &mcu_alert_gate::CHECK_MCU_ALERT_GATE_NODE,
    &mcu_arch_audit_gate::REPORT_MCU_ARCH_AUDIT_GATE_NODE,
    &mcu_arch_audit_gate::CHECK_MCU_ARCH_AUDIT_GATE_NODE,
    &mcu_budget_diff::REPORT_MCU_BUDGET_DIFF_NODE,
    &mcu_budget_diff::CHECK_MCU_BUDGET_DIFF_NODE,
    &mcu_calib_gate::REPORT_MCU_CALIB_GATE_NODE,
    &mcu_calib_gate::CHECK_MCU_CALIB_GATE_NODE,
    &mcu_calib_session_gate::REPORT_MCU_CALIB_SESSION_GATE_NODE,
    &mcu_calib_session_gate::CHECK_MCU_CALIB_SESSION_GATE_NODE,
    &mcu_camera_integrity_gate::REPORT_MCU_CAMERA_INTEGRITY_GATE_NODE,
    &mcu_camera_integrity_gate::CHECK_MCU_CAMERA_INTEGRITY_GATE_NODE,
    &mcu_clock_sync_gate::REPORT_MCU_CLOCK_SYNC_GATE_NODE,
    &mcu_clock_sync_gate::CHECK_MCU_CLOCK_SYNC_GATE_NODE,
    &mcu_compute_efficiency_gate::REPORT_MCU_COMPUTE_EFFICIENCY_GATE_NODE,
    &mcu_compute_efficiency_gate::CHECK_MCU_COMPUTE_EFFICIENCY_GATE_NODE,
    &mcu_core_balance_gate::REPORT_MCU_CORE_BALANCE_GATE_NODE,
    &mcu_core_balance_gate::CHECK_MCU_CORE_BALANCE_GATE_NODE,
    &mcu_display_health_gate::REPORT_MCU_DISPLAY_HEALTH_GATE_NODE,
    &mcu_display_health_gate::CHECK_MCU_DISPLAY_HEALTH_GATE_NODE,
    &mcu_display_subsystem_gate::REPORT_MCU_DISPLAY_SUBSYSTEM_GATE_NODE,
    &mcu_display_subsystem_gate::CHECK_MCU_DISPLAY_SUBSYSTEM_GATE_NODE,
    &mcu_dma_contention_gate::REPORT_MCU_DMA_CONTENTION_GATE_NODE,
    &mcu_dma_contention_gate::CHECK_MCU_DMA_CONTENTION_GATE_NODE,
    &mcu_exposure_gate::REPORT_MCU_EXPOSURE_GATE_NODE,
    &mcu_exposure_gate::CHECK_MCU_EXPOSURE_GATE_NODE,
    &mcu_fleet_beacons_gate::REPORT_MCU_FLEET_BEACONS_GATE_NODE,
    &mcu_fleet_beacons_gate::CHECK_MCU_FLEET_BEACONS_GATE_NODE,
    &mcu_fleet_executive_gate::REPORT_MCU_FLEET_EXECUTIVE_GATE_NODE,
    &mcu_fleet_executive_gate::CHECK_MCU_FLEET_EXECUTIVE_GATE_NODE,
    &mcu_fleet_manifest::REPORT_MCU_FLEET_MANIFEST_NODE,
    &mcu_fleet_manifest::CHECK_MCU_FLEET_MANIFEST_NODE,
    &mcu_fleet_peers_gate::REPORT_MCU_FLEET_PEERS_GATE_NODE,
    &mcu_fleet_peers_gate::CHECK_MCU_FLEET_PEERS_GATE_NODE,
    &mcu_frame_budget_gate::REPORT_MCU_FRAME_BUDGET_GATE_NODE,
    &mcu_frame_budget_gate::CHECK_MCU_FRAME_BUDGET_GATE_NODE,
    &mcu_frame_pacer_gate::REPORT_MCU_FRAME_PACER_GATE_NODE,
    &mcu_frame_pacer_gate::CHECK_MCU_FRAME_PACER_GATE_NODE,
    &mcu_full_fleet_health_gate::REPORT_MCU_FULL_FLEET_HEALTH_GATE_NODE,
    &mcu_full_fleet_health_gate::CHECK_MCU_FULL_FLEET_HEALTH_GATE_NODE,
    &mcu_full_node_health_gate::REPORT_MCU_FULL_NODE_HEALTH_GATE_NODE,
    &mcu_full_node_health_gate::CHECK_MCU_FULL_NODE_HEALTH_GATE_NODE,
    &mcu_health_rollup_gate::REPORT_MCU_HEALTH_ROLLUP_GATE_NODE,
    &mcu_health_rollup_gate::CHECK_MCU_HEALTH_ROLLUP_GATE_NODE,
    &mcu_image_pack::FIRMWARE_MCU_IMAGE_PACK_NODE,
    &mcu_image_pack::CHECK_MCU_IMAGE_PACK_NODE,
    &mcu_latency_gate::REPORT_MCU_LATENCY_GATE_NODE,
    &mcu_latency_gate::CHECK_MCU_LATENCY_GATE_NODE,
    &mcu_link_health_gate::REPORT_MCU_LINK_HEALTH_GATE_NODE,
    &mcu_link_health_gate::CHECK_MCU_LINK_HEALTH_GATE_NODE,
    &mcu_max_latency_sla_gate::REPORT_MCU_MAX_LATENCY_SLA_GATE_NODE,
    &mcu_max_latency_sla_gate::CHECK_MCU_MAX_LATENCY_SLA_GATE_NODE,
    &mcu_media_receipt_gate::REPORT_MCU_MEDIA_RECEIPT_GATE_NODE,
    &mcu_media_receipt_gate::CHECK_MCU_MEDIA_RECEIPT_GATE_NODE,
    &mcu_memory_headroom_gate::REPORT_MCU_MEMORY_HEADROOM_GATE_NODE,
    &mcu_memory_headroom_gate::CHECK_MCU_MEMORY_HEADROOM_GATE_NODE,
    &mcu_node_executive_gate::REPORT_MCU_NODE_EXECUTIVE_GATE_NODE,
    &mcu_node_executive_gate::CHECK_MCU_NODE_EXECUTIVE_GATE_NODE,
    &mcu_nvram_health_gate::REPORT_MCU_NVRAM_HEALTH_GATE_NODE,
    &mcu_nvram_health_gate::CHECK_MCU_NVRAM_HEALTH_GATE_NODE,
    &mcu_ops_health_gate::REPORT_MCU_OPS_HEALTH_GATE_NODE,
    &mcu_ops_health_gate::CHECK_MCU_OPS_HEALTH_GATE_NODE,
    &mcu_optics_gate::REPORT_MCU_OPTICS_GATE_NODE,
    &mcu_optics_gate::CHECK_MCU_OPTICS_GATE_NODE,
    &mcu_ota_rollout_gate::REPORT_MCU_OTA_ROLLOUT_GATE_NODE,
    &mcu_ota_rollout_gate::CHECK_MCU_OTA_ROLLOUT_GATE_NODE,
    &mcu_peripherals_health_gate::REPORT_MCU_PERIPHERALS_HEALTH_GATE_NODE,
    &mcu_peripherals_health_gate::CHECK_MCU_PERIPHERALS_HEALTH_GATE_NODE,
    &mcu_power_rails_gate::REPORT_MCU_POWER_RAILS_GATE_NODE,
    &mcu_power_rails_gate::CHECK_MCU_POWER_RAILS_GATE_NODE,
    &mcu_quad_stability_gate::REPORT_MCU_QUAD_STABILITY_GATE_NODE,
    &mcu_quad_stability_gate::CHECK_MCU_QUAD_STABILITY_GATE_NODE,
    &mcu_relay_link_gate::REPORT_MCU_RELAY_LINK_GATE_NODE,
    &mcu_relay_link_gate::CHECK_MCU_RELAY_LINK_GATE_NODE,
    &mcu_reliability_gate::REPORT_MCU_RELIABILITY_GATE_NODE,
    &mcu_reliability_gate::CHECK_MCU_RELIABILITY_GATE_NODE,
    &mcu_stage_profiler_gate::REPORT_MCU_STAGE_PROFILER_GATE_NODE,
    &mcu_stage_profiler_gate::CHECK_MCU_STAGE_PROFILER_GATE_NODE,
    &mcu_thermal_power_gate::REPORT_MCU_THERMAL_POWER_GATE_NODE,
    &mcu_thermal_power_gate::CHECK_MCU_THERMAL_POWER_GATE_NODE,
    &mcu_vision_budget_gate::REPORT_MCU_VISION_BUDGET_GATE_NODE,
    &mcu_vision_budget_gate::CHECK_MCU_VISION_BUDGET_GATE_NODE,
    &mcu_vision_compliance_gate::REPORT_MCU_VISION_COMPLIANCE_GATE_NODE,
    &mcu_vision_compliance_gate::CHECK_MCU_VISION_COMPLIANCE_GATE_NODE,
    &mcu_vision_pacing_gate::REPORT_MCU_VISION_PACING_GATE_NODE,
    &mcu_vision_pacing_gate::CHECK_MCU_VISION_PACING_GATE_NODE,
    &mcu_watchdog_gate::REPORT_MCU_WATCHDOG_GATE_NODE,
    &mcu_watchdog_gate::CHECK_MCU_WATCHDOG_GATE_NODE,
    &mcu_work_scheduler_gate::REPORT_MCU_WORK_SCHEDULER_GATE_NODE,
    &mcu_work_scheduler_gate::CHECK_MCU_WORK_SCHEDULER_GATE_NODE,
    &sbom::REPORT_CARGO_SBOM_NODE,
    &sbom_diff::REPORT_SBOM_DIFF_NODE,
    &soak_summary::FIRMWARE_SOAK_SUMMARY_NODE,
    &web_bundle::FIRMWARE_WEB_BUNDLE_NODE,
    &web_bundle::CHECK_WEB_BUNDLE_NODE,
    &web_partition::FIRMWARE_WEB_PARTITION_NODE,
];

/// [`report_build`] on a slice of layers, for a caller that has them in hand.
pub fn report_layers(
    store: &str,
    name: &str,
    layers: &[Layer],
    image: &Artifact,
    lock: &str,
    previous: &str,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(NAME))?;
    let image_object = image
        .object
        .object_ref()
        .ok_or_else(|| StepError::body(NAME, "the image is not in the store"))?;
    let mut key = KeyBuilder::new(NAME, 1)
        .config("image name", name)
        .config("lock", lock)
        .config("previous", previous.trim())
        .input("image", image_object.digest);
    for (i, layer) in layers.iter().enumerate() {
        let object = layer.tree.object.object_ref().ok_or_else(|| {
            StepError::body(
                NAME,
                format!("{}: its tree is not in the store", layer.owner),
            )
        })?;
        let mut entries = layer.tree.entries.clone();
        entries.sort();
        let modes: Vec<String> = entries
            .iter()
            .map(|e| format!("{} {:o} {} {}", e.path, e.mode, e.uid, e.gid))
            .collect();
        key = key
            .config(&format!("layer {i} owner"), &layer.owner)
            .config(&format!("layer {i} entries"), modes.join("\n"))
            .input(&format!("layer {i}"), object.digest);
    }
    let made = Step::new(&store, cx, NAME, key.finish()).look_up_or_make(
        &[("report", Path::new("report.json"))],
        |work| {
            let report = build(&store, name, layers, image_object, lock, previous)?;
            let text = serde_json::to_vec_pretty(&report).map_err(|e| StepError::body(NAME, e))?;
            std::fs::write(work.dir().join("report.json"), text)
                .map_err(|e| StepError::body(NAME, e))
        },
    )?;
    Ok(Artifact {
        kind: ArtifactKind::parse("report"),
        object: made.outputs["report"].into(),
    })
}

fn build(
    store: &Store,
    name: &str,
    layers: &[Layer],
    image: ObjectRef,
    lock: &str,
    previous: &str,
) -> Result<Report, StepError> {
    let image_bytes = std::fs::metadata(store.path(&image))
        .map_err(|e| StepError::body(NAME, format!("the image: {e}")))?
        .len();
    let lock = if lock.trim().is_empty() {
        Lock::default()
    } else {
        Lock::parse(lock).map_err(|e| StepError::body(NAME, format!("the lock: {e}")))?
    };
    let owners: Vec<&str> = layers.iter().map(|layer| layer.owner.as_str()).collect();
    let (files, components) =
        collect::files(store, layers).map_err(|e| StepError::body(NAME, e))?;
    let total_bytes = files.iter().map(|file| file.bytes).sum();
    let previous_report = read_previous(store, previous)?;
    let mut report = Report {
        format: FORMAT.to_string(),
        version: VERSION,
        image: name.to_string(),
        image_object: image.to_string(),
        image_bytes,
        sources: collect::sources(&lock, &owners),
        components,
        files,
        total_bytes,
        previous: previous_report
            .as_ref()
            .map(|_| previous.trim().to_string()),
        delta: None,
    };
    report.delta = previous_report
        .as_ref()
        .map(|before| delta::compare(before, &report));
    Ok(report)
}

/// The report a store reference names, when one is given.
fn read_previous(store: &Store, previous: &str) -> Result<Option<Report>, StepError> {
    let text = previous.trim();
    if text.is_empty() {
        return Ok(None);
    }
    let object: ObjectRef = text
        .parse()
        .map_err(|e| StepError::body(NAME, format!("the previous report: {e}")))?;
    if object.kind != Kind::File {
        return Err(StepError::body(
            NAME,
            format!("the previous report `{text}` is not a file"),
        ));
    }
    let bytes = std::fs::read(store.path(&object))
        .map_err(|e| StepError::body(NAME, format!("the previous report `{text}`: {e}")))?;
    let report: Report = serde_json::from_slice(&bytes)
        .map_err(|e| StepError::body(NAME, format!("the previous report `{text}`: {e}")))?;
    if report.format != FORMAT {
        return Err(StepError::body(
            NAME,
            format!("the previous report `{text}` is not a {FORMAT}"),
        ));
    }
    Ok(Some(report))
}
