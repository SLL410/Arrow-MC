//! Consolidated N3/N4 outer-entrypoint contracts (D-036).
//! Keep new test modules under this single integration test crate so they
//! share one linker invocation and one pinned official-data load.

#[path = "t2_n3_wiring_suite/arw_region_store_and_drops_contracts.rs"]
mod arw_region_store_and_drops_contracts;
#[path = "t2_n3_wiring_suite/arw_v2_and_persist_wal_contracts.rs"]
mod arw_v2_and_persist_wal_contracts;
#[path = "t2_n3_wiring_suite/arw_v2_live_boot_gate.rs"]
mod arw_v2_live_boot_gate;
#[path = "t2_n3_wiring_suite/chest_obstruction_gate.rs"]
mod chest_obstruction_gate;
#[path = "t2_n3_wiring_suite/chunk_and_arw_contracts.rs"]
mod chunk_and_arw_contracts;
#[path = "t2_n3_wiring_suite/chunk_view_gate.rs"]
mod chunk_view_gate;
#[path = "t2_n3_wiring_suite/common.rs"]
mod common;
#[path = "t2_n3_wiring_suite/container_break_crash_gate.rs"]
mod container_break_crash_gate;
#[path = "t2_n3_wiring_suite/container_break_gate.rs"]
mod container_break_gate;
#[path = "t2_n3_wiring_suite/container_crash_gate.rs"]
mod container_crash_gate;
#[path = "t2_n3_wiring_suite/container_family_gate.rs"]
mod container_family_gate;
#[path = "t2_n3_wiring_suite/container_menu_and_official_contracts.rs"]
mod container_menu_and_official_contracts;
#[path = "t2_n3_wiring_suite/container_physics_entity_contracts.rs"]
mod container_physics_entity_contracts;
#[path = "t2_n3_wiring_suite/cook_restart_gate.rs"]
mod cook_restart_gate;
#[path = "t2_n3_wiring_suite/hopper_pickup_gate.rs"]
mod hopper_pickup_gate;
#[path = "t2_n3_wiring_suite/hygiene_contracts.rs"]
mod hygiene_contracts;
#[path = "t2_n3_wiring_suite/io_pool_gate.rs"]
mod io_pool_gate;
#[path = "t2_n3_wiring_suite/live_container_gate.rs"]
mod live_container_gate;
#[path = "t2_n3_wiring_suite/live_drop_motion_gate.rs"]
mod live_drop_motion_gate;
#[path = "t2_n3_wiring_suite/n3a_ram_spike_and_fast_join_contracts.rs"]
mod n3a_ram_spike_and_fast_join_contracts;
#[path = "t2_n3_wiring_suite/neighbor_container_and_hotpath_contracts.rs"]
mod neighbor_container_and_hotpath_contracts;
#[path = "t2_n3_wiring_suite/perf_invariants.rs"]
mod perf_invariants;
#[path = "t2_n3_wiring_suite/real_telemetry_and_idle_gate.rs"]
mod real_telemetry_and_idle_gate;
#[path = "t2_n3_wiring_suite/slotbox_and_be_contracts.rs"]
mod slotbox_and_be_contracts;
#[path = "t2_n3_wiring_suite/small_menu_gate.rs"]
mod small_menu_gate;
#[path = "t2_n3_wiring_suite/socket_guard_gate.rs"]
mod socket_guard_gate;
#[path = "t2_n3_wiring_suite/startup_area_gate.rs"]
mod startup_area_gate;
#[path = "t2_n3_wiring_suite/tick_driver_gate.rs"]
mod tick_driver_gate;
