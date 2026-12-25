// AI-hint: One module per ported MiOS tool group; each lists the program names it answers to in TOOLS.
// AI-related: src/mios-rs/mios-runtime/src/lib.rs
pub mod __init__;
pub mod a2a_mdns;
pub mod accelerator_router;
pub mod ai_tag;
pub mod approval;
pub mod ast_merge;
pub mod attestation;
pub mod audio_feedback;
pub mod audit_chain;
pub mod auditd_rules;
pub mod baremetal_install;
pub mod battery_passthrough;
pub mod bcachefs_tier;
pub mod biometric_lock;
pub mod bitperfect_mgr;
pub mod ble;
pub mod buffer_pool;
pub mod capabilities;
pub mod check_template_conformance;
pub mod check_template_registry;
pub mod cilium_bgp;
pub mod cli_init;
pub mod clipboard_sync;
pub mod cockpit_ceph;
pub mod composefs_verify;
pub mod config;
pub mod config_history;
pub mod container_gc;
pub mod coredump_sanitizer;
pub mod cosign_verify;
pub mod cpu_governor;
pub mod cpu_topology;
pub mod crash_dedupe;
pub mod crash_triage;
pub mod crdt;
pub mod crypto;
pub mod cu_base;
pub mod cu_ground;
pub mod cu_input;
pub mod cu_portal;
pub mod cu_screen;
pub mod cu_windows;
pub mod cve_scan;
pub mod diff_accrual;
pub mod diff_auditor;
pub mod diff_snapshot;
pub mod discovery;
pub mod dkms_engine;
pub mod drift_reconciler;
pub mod editor_config_gen;
pub mod energyd;
pub mod fand;
pub mod fastboot_mgr;
pub mod fido2_enroll;
pub mod fido2_manager;
pub mod firstboot_wizard;
pub mod focus_audio;
pub mod font_scaler;
pub mod fuzz_harness;
pub mod gnome_extension;
pub mod gpu_slice;
pub mod gpu_terminal;
pub mod greenboot_gate;
pub mod grype_scan;
pub mod hugepages_mgr;
pub mod image_bake;
pub mod inventory_monitor;
pub mod iommu_parser;
pub mod iso_generate;
pub mod lfs_pull;
pub mod libei_input;
pub mod livepatch_mgr;
pub mod lockdown_probe;
pub mod log_archiver;
pub mod looking_glass;
pub mod materialize_config_toml;
pub mod materialize_user_config;
pub mod mdns_mesh;
pub mod memory_compact;
pub mod microvm_bridge;
pub mod microvm_migrate;
pub mod mios_a2a_discover;
pub mod mios_account_sync;
pub mod mios_adguard_firstboot;
pub mod mios_agy_handoff;
pub mod mios_ai_capabilities_gen;
pub mod mios_ai_metadata;
pub mod mios_apply;
pub mod mios_asr;
pub mod mios_attest_server;
pub mod mios_audio_aec;
pub mod mios_backup_pgvector;
pub mod mios_backup_remote;
pub mod mios_bench;
pub mod mios_bench_storage;
pub mod mios_blade_enroll;
pub mod mios_bluetooth;
pub mod mios_boot_chain_verify;
pub mod mios_cdi_gen;
pub mod mios_cdp_fetch;
pub mod mios_ceph_snap;
pub mod mios_cephfs_provision;
pub mod mios_cephfs_quota;
pub mod mios_codebase_index;
pub mod mios_codemode_api;
pub mod mios_coderun_codemode;
pub mod mios_compact;
pub mod mios_composefs_validator;
pub mod mios_computer_use;
pub mod mios_computer_use_server;
pub mod mios_core_sched;
pub mod mios_cpu_gemm;
pub mod mios_crash_parse;
pub mod mios_credential;
pub mod mios_cron_director;
pub mod mios_cron_schedule;
pub mod mios_daemon;
pub mod mios_db_doctor;
pub mod mios_db_export;
pub mod mios_db_migrate;
pub mod mios_db_ssot_export;
pub mod mios_discord_send;
pub mod mios_disk_encrypt;
pub mod mios_docgen;
pub mod mios_dock_app_inventory;
pub mod mios_dock_icon_assets;
pub mod mios_dotfiles;
pub mod mios_dotfiles_render;
pub mod mios_finetune_dataset;
pub mod mios_firecrawl;
pub mod mios_firewall_isolate;
pub mod mios_flatpak_lockdown;
pub mod mios_gamemode_helper;
pub mod mios_gamepad_hypr3d;
pub mod mios_generate_icons;
pub mod mios_git_pre_commit;
pub mod mios_handoff;
pub mod mios_hardware_fallback;
pub mod mios_hardware_profile;
pub mod mios_hermes_discord_reactions_patch;
pub mod mios_ide_native_preflight;
pub mod mios_ide_ssh;
pub mod mios_ingest;
pub mod mios_install_provenance;
pub mod mios_ipkvm_manager;
pub mod mios_k3s_agent_guard;
pub mod mios_k3s_cluster_config;
pub mod mios_k3s_tailscale_frontdoors;
pub mod mios_k3s_volume;
pub mod mios_keys;
pub mod mios_kg;
pub mod mios_knowledge_add;
pub mod mios_knowledge_search;
pub mod mios_lane_view;
pub mod mios_launcher_daemon;
pub mod mios_ledger_sync;
pub mod mios_log_streamer;
pub mod mios_login_db;
pub mod mios_lsfs;
pub mod mios_luks_enroll;
pub mod mios_luks_rotate;
pub mod mios_manual;
pub mod mios_mcp_gateway;
pub mod mios_mcp_wire;
pub mod mios_mesh_lanes;
pub mod mios_microvm;
pub mod mios_model_router;
pub mod mios_models;
pub mod mios_models_firstboot;
pub mod mios_nanokvm_render;
pub mod mios_netflowd;
pub mod mios_new;
pub mod mios_node_wire;
pub mod mios_numa_alloc;
pub mod mios_os_control;
pub mod mios_os_recipe;
pub mod mios_osk_focus;
pub mod mios_owui_accounts;
pub mod mios_owui_apply_knowledge;
pub mod mios_owui_apply_system_prompt;
pub mod mios_owui_bootstrap_admin;
pub mod mios_owui_install_computer_use;
pub mod mios_owui_install_skills;
pub mod mios_owui_install_tools;
pub mod mios_owui_signin;
pub mod mios_passport;
pub mod mios_pc_control;
pub mod mios_pc_vision;
pub mod mios_people_merge;
pub mod mios_pg_query;
pub mod mios_pgvector_copy;
pub mod mios_pgvector_optimize;
pub mod mios_policy_arbiter;
pub mod mios_portal_icons;
pub mod mios_portal_probe;
pub mod mios_portal_tree;
pub mod mios_portal_winpack;
pub mod mios_pstore;
pub mod mios_rdp_rfb_bridge;
pub mod mios_rechunk;
pub mod mios_registry;
pub mod mios_registry_config;
pub mod mios_screen_stream;
pub mod mios_shadow_test;
pub mod mios_shell_session;
pub mod mios_sign_in_helper;
pub mod mios_skills;
pub mod mios_snapshot_restore;
pub mod mios_socket_swap;
pub mod mios_storage_segregate;
pub mod mios_subuid_alloc;
pub mod mios_suggestion_refresh;
pub mod mios_sync_theme;
pub mod mios_sync_toml;
pub mod mios_sys_env;
pub mod mios_sys_sync;
pub mod mios_system_status;
pub mod mios_tailscale_sync;
pub mod mios_text_edit;
pub mod mios_theme_broadcast;
pub mod mios_theme_render;
pub mod mios_thermald;
pub mod mios_tmpfs_spill;
pub mod mios_toml_get;
pub mod mios_translate;
pub mod mios_unit_presets;
pub mod mios_usbguard;
pub mod mios_user_cephfs;
pub mod mios_version_lint;
pub mod mios_video_encoder_probe;
pub mod mios_vscode_custom_css;
pub mod mios_web_extract;
pub mod mios_web_search;
pub mod mios_win_scan;
pub mod mios_window_region;
pub mod mios_wol_proxy;
pub mod mios_workspace_guard;
pub mod mios_workspace_peer;
pub mod mios_wsl_export;
pub mod mios_wsl_sshd_ports;
pub mod model_matrix_alloc;
pub mod multimonitor_sync;
pub mod native_storage;
pub mod nccl_tune;
pub mod net_segmentation;
pub mod nix_project;
pub mod nm_preseed;
pub mod notification_daemon;
pub mod oci_extractor;
pub mod opal_luks_partition;
pub mod paged_attention;
pub mod panic_rollback;
pub mod partition_dualboot;
pub mod pipewire_bridge;
pub mod plugin_demo;
pub mod powerd;
pub mod pre_commit;
pub mod pruning;
pub mod ptp_time_sync;
pub mod reconcile_dag;
pub mod remote_attestation;
pub mod roaming_seat;
pub mod sandbox;
pub mod scheduler;
pub mod secret_mem;
pub mod seed_db_config;
pub mod self_heal;
pub mod selinux_policy;
pub mod session_migrate;
pub mod setup_looking_glass;
pub mod shm_ring;
pub mod slsa_provenance;
pub mod smart_health;
pub mod smartcard_mux;
pub mod snapshot;
pub mod speculative;
pub mod spiffe_identity;
pub mod split_dns;
pub mod status_bar;
pub mod storage_verify;
pub mod synthetic_qa;
pub mod theme_sync;
pub mod traversal;
pub mod uid_enforce;
pub mod uki_enroll;
pub mod usb_format;
pub mod usb_hotplug;
pub mod varlink_activator;
pub mod verify_boot_chain;
pub mod vfio_bind;
pub mod virtiofs_mount;
pub mod vpn_killswitch;
pub mod vram_sanitize;
pub mod vram_swap;
pub mod vtpm_provision;
pub mod wakeword;
pub mod wallpaperd;
pub mod wasm_sandbox;
pub mod webrtc_stream;
pub mod wm_config_gen;

pub(crate) const ALL: &[&[crate::Tool]] = &[
    crate::shared::mios_access::TOOLS,
    crate::shared::mios_agent_helpers::TOOLS,
    crate::shared::mios_callers::TOOLS,
    crate::shared::mios_cli::TOOLS,
    crate::shared::mios_comments::TOOLS,
    crate::shared::mios_credentials::TOOLS,
    crate::shared::mios_db_config::TOOLS,
    crate::shared::mios_db_login::TOOLS,
    crate::shared::mios_fleet_peers::TOOLS,
    crate::shared::mios_oscontrol_client::TOOLS,
    crate::shared::mios_owui_accounts::TOOLS,
    crate::shared::mios_people::TOOLS,
    crate::shared::wire::TOOLS,
    __init__::TOOLS,
    a2a_mdns::TOOLS,
    accelerator_router::TOOLS,
    ai_tag::TOOLS,
    approval::TOOLS,
    ast_merge::TOOLS,
    attestation::TOOLS,
    audio_feedback::TOOLS,
    audit_chain::TOOLS,
    auditd_rules::TOOLS,
    baremetal_install::TOOLS,
    battery_passthrough::TOOLS,
    bcachefs_tier::TOOLS,
    biometric_lock::TOOLS,
    bitperfect_mgr::TOOLS,
    ble::TOOLS,
    buffer_pool::TOOLS,
    capabilities::TOOLS,
    check_template_conformance::TOOLS,
    check_template_registry::TOOLS,
    cilium_bgp::TOOLS,
    cli_init::TOOLS,
    clipboard_sync::TOOLS,
    cockpit_ceph::TOOLS,
    composefs_verify::TOOLS,
    config::TOOLS,
    config_history::TOOLS,
    container_gc::TOOLS,
    coredump_sanitizer::TOOLS,
    cosign_verify::TOOLS,
    cpu_governor::TOOLS,
    cpu_topology::TOOLS,
    crash_dedupe::TOOLS,
    crash_triage::TOOLS,
    crdt::TOOLS,
    crypto::TOOLS,
    cu_base::TOOLS,
    cu_ground::TOOLS,
    cu_input::TOOLS,
    cu_portal::TOOLS,
    cu_screen::TOOLS,
    cu_windows::TOOLS,
    cve_scan::TOOLS,
    diff_accrual::TOOLS,
    diff_auditor::TOOLS,
    diff_snapshot::TOOLS,
    discovery::TOOLS,
    dkms_engine::TOOLS,
    drift_reconciler::TOOLS,
    editor_config_gen::TOOLS,
    energyd::TOOLS,
    fand::TOOLS,
    fastboot_mgr::TOOLS,
    fido2_enroll::TOOLS,
    fido2_manager::TOOLS,
    firstboot_wizard::TOOLS,
    focus_audio::TOOLS,
    font_scaler::TOOLS,
    fuzz_harness::TOOLS,
    gnome_extension::TOOLS,
    gpu_slice::TOOLS,
    gpu_terminal::TOOLS,
    greenboot_gate::TOOLS,
    grype_scan::TOOLS,
    hugepages_mgr::TOOLS,
    image_bake::TOOLS,
    inventory_monitor::TOOLS,
    iommu_parser::TOOLS,
    iso_generate::TOOLS,
    lfs_pull::TOOLS,
    libei_input::TOOLS,
    livepatch_mgr::TOOLS,
    lockdown_probe::TOOLS,
    log_archiver::TOOLS,
    looking_glass::TOOLS,
    materialize_config_toml::TOOLS,
    materialize_user_config::TOOLS,
    mdns_mesh::TOOLS,
    memory_compact::TOOLS,
    microvm_bridge::TOOLS,
    microvm_migrate::TOOLS,
    mios_a2a_discover::TOOLS,
    mios_account_sync::TOOLS,
    mios_adguard_firstboot::TOOLS,
    mios_agy_handoff::TOOLS,
    mios_ai_capabilities_gen::TOOLS,
    mios_ai_metadata::TOOLS,
    mios_apply::TOOLS,
    mios_asr::TOOLS,
    mios_attest_server::TOOLS,
    mios_audio_aec::TOOLS,
    mios_backup_pgvector::TOOLS,
    mios_backup_remote::TOOLS,
    mios_bench::TOOLS,
    mios_bench_storage::TOOLS,
    mios_blade_enroll::TOOLS,
    mios_bluetooth::TOOLS,
    mios_boot_chain_verify::TOOLS,
    mios_cdi_gen::TOOLS,
    mios_cdp_fetch::TOOLS,
    mios_ceph_snap::TOOLS,
    mios_cephfs_provision::TOOLS,
    mios_cephfs_quota::TOOLS,
    mios_codebase_index::TOOLS,
    mios_codemode_api::TOOLS,
    mios_coderun_codemode::TOOLS,
    mios_compact::TOOLS,
    mios_composefs_validator::TOOLS,
    mios_computer_use::TOOLS,
    mios_computer_use_server::TOOLS,
    mios_core_sched::TOOLS,
    mios_cpu_gemm::TOOLS,
    mios_crash_parse::TOOLS,
    mios_credential::TOOLS,
    mios_cron_director::TOOLS,
    mios_cron_schedule::TOOLS,
    mios_daemon::TOOLS,
    mios_db_doctor::TOOLS,
    mios_db_export::TOOLS,
    mios_db_migrate::TOOLS,
    mios_db_ssot_export::TOOLS,
    mios_discord_send::TOOLS,
    mios_disk_encrypt::TOOLS,
    mios_docgen::TOOLS,
    mios_dock_app_inventory::TOOLS,
    mios_dock_icon_assets::TOOLS,
    mios_dotfiles::TOOLS,
    mios_dotfiles_render::TOOLS,
    mios_finetune_dataset::TOOLS,
    mios_firecrawl::TOOLS,
    mios_firewall_isolate::TOOLS,
    mios_flatpak_lockdown::TOOLS,
    mios_gamemode_helper::TOOLS,
    mios_gamepad_hypr3d::TOOLS,
    mios_generate_icons::TOOLS,
    mios_git_pre_commit::TOOLS,
    mios_handoff::TOOLS,
    mios_hardware_fallback::TOOLS,
    mios_hardware_profile::TOOLS,
    mios_hermes_discord_reactions_patch::TOOLS,
    mios_ide_native_preflight::TOOLS,
    mios_ide_ssh::TOOLS,
    mios_ingest::TOOLS,
    mios_install_provenance::TOOLS,
    mios_ipkvm_manager::TOOLS,
    mios_k3s_agent_guard::TOOLS,
    mios_k3s_cluster_config::TOOLS,
    mios_k3s_tailscale_frontdoors::TOOLS,
    mios_k3s_volume::TOOLS,
    mios_keys::TOOLS,
    mios_kg::TOOLS,
    mios_knowledge_add::TOOLS,
    mios_knowledge_search::TOOLS,
    mios_lane_view::TOOLS,
    mios_launcher_daemon::TOOLS,
    mios_ledger_sync::TOOLS,
    mios_log_streamer::TOOLS,
    mios_login_db::TOOLS,
    mios_lsfs::TOOLS,
    mios_luks_enroll::TOOLS,
    mios_luks_rotate::TOOLS,
    mios_manual::TOOLS,
    mios_mcp_gateway::TOOLS,
    mios_mcp_wire::TOOLS,
    mios_mesh_lanes::TOOLS,
    mios_microvm::TOOLS,
    mios_model_router::TOOLS,
    mios_models::TOOLS,
    mios_models_firstboot::TOOLS,
    mios_nanokvm_render::TOOLS,
    mios_netflowd::TOOLS,
    mios_new::TOOLS,
    mios_node_wire::TOOLS,
    mios_numa_alloc::TOOLS,
    mios_os_control::TOOLS,
    mios_os_recipe::TOOLS,
    mios_osk_focus::TOOLS,
    mios_owui_accounts::TOOLS,
    mios_owui_apply_knowledge::TOOLS,
    mios_owui_apply_system_prompt::TOOLS,
    mios_owui_bootstrap_admin::TOOLS,
    mios_owui_install_computer_use::TOOLS,
    mios_owui_install_skills::TOOLS,
    mios_owui_install_tools::TOOLS,
    mios_owui_signin::TOOLS,
    mios_passport::TOOLS,
    mios_pc_control::TOOLS,
    mios_pc_vision::TOOLS,
    mios_people_merge::TOOLS,
    mios_pg_query::TOOLS,
    mios_pgvector_copy::TOOLS,
    mios_pgvector_optimize::TOOLS,
    mios_policy_arbiter::TOOLS,
    mios_portal_icons::TOOLS,
    mios_portal_probe::TOOLS,
    mios_portal_tree::TOOLS,
    mios_portal_winpack::TOOLS,
    mios_pstore::TOOLS,
    mios_rdp_rfb_bridge::TOOLS,
    mios_rechunk::TOOLS,
    mios_registry::TOOLS,
    mios_registry_config::TOOLS,
    mios_screen_stream::TOOLS,
    mios_shadow_test::TOOLS,
    mios_shell_session::TOOLS,
    mios_sign_in_helper::TOOLS,
    mios_skills::TOOLS,
    mios_snapshot_restore::TOOLS,
    mios_socket_swap::TOOLS,
    mios_storage_segregate::TOOLS,
    mios_subuid_alloc::TOOLS,
    mios_suggestion_refresh::TOOLS,
    mios_sync_theme::TOOLS,
    mios_sync_toml::TOOLS,
    mios_sys_env::TOOLS,
    mios_sys_sync::TOOLS,
    mios_system_status::TOOLS,
    mios_tailscale_sync::TOOLS,
    mios_text_edit::TOOLS,
    mios_theme_broadcast::TOOLS,
    mios_theme_render::TOOLS,
    mios_thermald::TOOLS,
    mios_tmpfs_spill::TOOLS,
    mios_toml_get::TOOLS,
    mios_translate::TOOLS,
    mios_unit_presets::TOOLS,
    mios_usbguard::TOOLS,
    mios_user_cephfs::TOOLS,
    mios_version_lint::TOOLS,
    mios_video_encoder_probe::TOOLS,
    mios_vscode_custom_css::TOOLS,
    mios_web_extract::TOOLS,
    mios_web_search::TOOLS,
    mios_win_scan::TOOLS,
    mios_window_region::TOOLS,
    mios_wol_proxy::TOOLS,
    mios_workspace_guard::TOOLS,
    mios_workspace_peer::TOOLS,
    mios_wsl_export::TOOLS,
    mios_wsl_sshd_ports::TOOLS,
    model_matrix_alloc::TOOLS,
    multimonitor_sync::TOOLS,
    native_storage::TOOLS,
    nccl_tune::TOOLS,
    net_segmentation::TOOLS,
    nix_project::TOOLS,
    nm_preseed::TOOLS,
    notification_daemon::TOOLS,
    oci_extractor::TOOLS,
    opal_luks_partition::TOOLS,
    paged_attention::TOOLS,
    panic_rollback::TOOLS,
    partition_dualboot::TOOLS,
    pipewire_bridge::TOOLS,
    plugin_demo::TOOLS,
    powerd::TOOLS,
    pre_commit::TOOLS,
    pruning::TOOLS,
    ptp_time_sync::TOOLS,
    reconcile_dag::TOOLS,
    remote_attestation::TOOLS,
    roaming_seat::TOOLS,
    sandbox::TOOLS,
    scheduler::TOOLS,
    secret_mem::TOOLS,
    seed_db_config::TOOLS,
    self_heal::TOOLS,
    selinux_policy::TOOLS,
    session_migrate::TOOLS,
    setup_looking_glass::TOOLS,
    shm_ring::TOOLS,
    slsa_provenance::TOOLS,
    smart_health::TOOLS,
    smartcard_mux::TOOLS,
    snapshot::TOOLS,
    speculative::TOOLS,
    spiffe_identity::TOOLS,
    split_dns::TOOLS,
    status_bar::TOOLS,
    storage_verify::TOOLS,
    synthetic_qa::TOOLS,
    theme_sync::TOOLS,
    traversal::TOOLS,
    uid_enforce::TOOLS,
    uki_enroll::TOOLS,
    usb_format::TOOLS,
    usb_hotplug::TOOLS,
    varlink_activator::TOOLS,
    verify_boot_chain::TOOLS,
    vfio_bind::TOOLS,
    virtiofs_mount::TOOLS,
    vpn_killswitch::TOOLS,
    vram_sanitize::TOOLS,
    vram_swap::TOOLS,
    vtpm_provision::TOOLS,
    wakeword::TOOLS,
    wallpaperd::TOOLS,
    wasm_sandbox::TOOLS,
    webrtc_stream::TOOLS,
    wm_config_gen::TOOLS,
];
