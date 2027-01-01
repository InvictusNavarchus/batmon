#![allow(clippy::float_cmp)]

use super::*;

fn sample(ts: &str, charge_pct: f64) -> Sample {
    Sample {
        ac_online: None,
        battery_health: None,
        battery_id: None,
        ts: ts.to_owned(),
        charge_pct: Some(charge_pct),
        status: "Discharging".to_owned(),
        power_state: PowerState::Discharging,
        energy_wh: Some(45.0),
        energy_full_wh: Some(50.0),
        energy_design_wh: Some(53.0),
        power_w: Some(11.5),
        voltage_v: Some(15.4),
        voltage_design_v: Some(15.4),
        cycle_count: Some(120),
        estimated_cycle_count: Some(0.0),
        battery_temp_c: Some(32.1),
        health_pct: Some(94.3),
        is_charging: false,
        is_present: true,
        time_to_empty_s: Some(9_000),
        time_to_full_s: None,
        cpu_temp_c: Some(55.5),
        gpu_temp_c: Some(48.0),
        system_drive_temp_c: Some(41.0),
        cpu_pct: Some(12.5),
        mem_pct: Some(38.2),
        top_processes: Some(r#"[{"name":"firefox","cpu":4.2,"mem":8.1,"count":3}]"#.to_owned()),
        cpu_freq_mhz: Some(2_800.0),
        gpu_pct: Some(3.0),
        gpu_power_w: Some(6.25),
        load1: Some(0.42),
        iowait_pct: Some(1.2),
        procs_blocked: Some(0),
        dirty_kb: Some(4_096),
        psi_io_some: Some(0.15),
        psi_io_full: Some(0.0),
        psi_mem_some: Some(0.25),
        psi_mem_full: Some(0.05),
        boot_id: Some("boot-uuid-1".to_owned()),
        uptime_s: Some(1_000.0),
    }
}

#[test]
fn a_fresh_store_has_no_rows() {
    let store = Store::open_in_memory(Database::Historical).unwrap();
    assert_eq!(store.latest().unwrap(), None);
}

#[test]
fn every_column_survives_a_round_trip() {
    // The insert list and the row mapper are written out by hand; this is
    // what catches one of them drifting from the other.
    let store = Store::open_in_memory(Database::Debug).unwrap();
    let original = sample("2026-09-06T00:00:00.000Z", 82.5);

    store.insert(&original).unwrap();

    assert_eq!(store.latest().unwrap().unwrap(), original);
}

#[test]
fn latest_returns_the_most_recently_inserted_row() {
    let store = Store::open_in_memory(Database::Debug).unwrap();
    store
        .insert(&sample("2026-09-06T00:00:00.000Z", 80.0))
        .unwrap();
    store
        .insert(&sample("2026-09-06T00:00:01.000Z", 79.0))
        .unwrap();

    let latest = store.latest().unwrap().unwrap();
    assert_eq!(latest.ts, "2026-09-06T00:00:01.000Z");
    assert_eq!(latest.charge_pct, Some(79.0));
}

#[test]
fn inserting_with_integration_returns_the_previous_row_and_accrues_cycles() {
    let store = Store::open_in_memory(Database::Historical).unwrap();

    let mut first = Sample {
        energy_wh: Some(50.0),
        estimated_cycle_count: Some(2.0),
        ..sample("2026-09-06T00:00:00.000Z", 90.0)
    };
    assert_eq!(store.insert_integrating_cycles(&mut first).unwrap(), None);
    assert_eq!(
        first.estimated_cycle_count.unwrap(),
        0.0,
        "no history to carry"
    );

    let mut second = Sample {
        energy_wh: Some(44.7), // 5.3 Wh out of a 53 Wh design capacity
        ..sample("2026-09-06T00:01:00.000Z", 80.0)
    };
    let previous = store
        .insert_integrating_cycles(&mut second)
        .unwrap()
        .unwrap();

    assert_eq!(previous.ts, "2026-09-06T00:00:00.000Z");
    assert!((second.estimated_cycle_count.unwrap() - 0.1).abs() < 1e-9);
}

#[test]
fn integration_writes_the_computed_value_back_to_the_caller() {
    // The one-shot path depends on this: it stores the same sample to both
    // databases, and the flight recorder must receive the integrated value.
    let store = Store::open_in_memory(Database::Historical).unwrap();
    store
        .insert(&Sample {
            energy_wh: Some(50.0),
            ..sample("2026-09-06T00:00:00.000Z", 90.0)
        })
        .unwrap();

    let mut next = Sample {
        energy_wh: Some(44.7),
        estimated_cycle_count: Some(999.0),
        ..sample("2026-09-06T00:01:00.000Z", 80.0)
    };
    store.insert_integrating_cycles(&mut next).unwrap();

    assert!(
        next.estimated_cycle_count.unwrap() < 1.0,
        "caller's value was not replaced"
    );
}

/// The `ts` of every row, oldest first.
fn timestamps(store: &Store) -> Vec<String> {
    let mut statement = store
        .conn
        .prepare("SELECT ts FROM samples ORDER BY id")
        .unwrap();
    statement
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

#[test]
fn retain_newest_keeps_exactly_the_newest_rows() {
    let store = Store::open_in_memory(Database::Debug).unwrap();
    for second in 0..5 {
        store
            .insert(&sample(&format!("2026-09-06T00:00:0{second}.000Z"), 80.0))
            .unwrap();
    }

    let removed = store.retain_newest(3).unwrap();

    assert_eq!(removed, 2);
    assert_eq!(
        timestamps(&store),
        [
            "2026-09-06T00:00:02.000Z",
            "2026-09-06T00:00:03.000Z",
            "2026-09-06T00:00:04.000Z",
        ]
    );
}

#[test]
fn retain_newest_ignores_how_old_the_rows_are() {
    // The point of counting rows: a run recorded before a long power-off is
    // still the most recent recording, however long ago it was.
    let store = Store::open_in_memory(Database::Debug).unwrap();
    store
        .insert(&sample("2020-01-01T00:00:00.000Z", 70.0))
        .unwrap();
    store
        .insert(&sample("2026-09-06T00:00:00.000Z", 65.0))
        .unwrap();

    assert_eq!(store.retain_newest(21_600).unwrap(), 0);
    assert_eq!(store.row_count().unwrap(), 2);
}

#[test]
fn retain_newest_is_exact_across_gaps_in_ids() {
    // A deleted row in the middle leaves a hole in `id`. Arithmetic on
    // `MAX(id)` would then keep one row too few; finding the boundary row by
    // position does not.
    let store = Store::open_in_memory(Database::Debug).unwrap();
    for second in 0..6 {
        store
            .insert(&sample(&format!("2026-09-06T00:00:0{second}.000Z"), 80.0))
            .unwrap();
    }
    store
        .conn
        .execute(
            "DELETE FROM samples WHERE ts = '2026-09-06T00:00:04.000Z'",
            [],
        )
        .unwrap();

    store.retain_newest(3).unwrap();

    assert_eq!(
        timestamps(&store),
        [
            "2026-09-06T00:00:02.000Z",
            "2026-09-06T00:00:03.000Z",
            "2026-09-06T00:00:05.000Z",
        ]
    );
}

#[test]
fn retain_newest_refuses_a_non_positive_row_count() {
    let store = Store::open_in_memory(Database::Debug).unwrap();
    store
        .insert(&sample("2026-09-06T00:00:00.000Z", 80.0))
        .unwrap();

    for rows in [0, -6] {
        assert!(
            matches!(
                store.retain_newest(rows),
                Err(StoreError::InvalidRetention { .. })
            ),
            "retaining {rows} rows should be refused"
        );
    }

    assert!(
        store.latest().unwrap().is_some(),
        "a refused prune must not have deleted anything"
    );
}

#[test]
fn retain_newest_on_an_empty_database_is_a_no_op() {
    let store = Store::open_in_memory(Database::Debug).unwrap();
    assert_eq!(store.retain_newest(21_600).unwrap(), 0);
}

#[test]
fn integer_flags_read_back_as_booleans() {
    let store = Store::open_in_memory(Database::Debug).unwrap();
    store
        .conn
        .execute(
            "INSERT INTO samples (ts, status, is_charging, is_present)
             VALUES ('2026-09-06T00:00:00.000Z', 'Charging', 1, 0)",
            [],
        )
        .unwrap();

    let row = store.latest().unwrap().unwrap();
    assert!(row.is_charging);
    assert!(!row.is_present);
}

#[test]
fn a_legacy_row_with_no_power_state_is_repaired_from_its_status() {
    // Not hypothetical: 19,144 of the 19,176 rows in the historical database
    // on this machine predate schema version 6 and have a NULL here.
    let store = Store::open_in_memory(Database::Historical).unwrap();
    store
        .conn
        .execute(
            "INSERT INTO samples (ts, status, power_state)
             VALUES ('2026-08-15T16:51:39.025Z', 'Discharging', NULL)",
            [],
        )
        .unwrap();

    assert_eq!(
        store.latest().unwrap().unwrap().power_state,
        PowerState::Discharging
    );
}

#[test]
fn an_unrecognised_stored_power_state_falls_back_to_the_status() {
    let store = Store::open_in_memory(Database::Historical).unwrap();
    store
        .conn
        .execute(
            "INSERT INTO samples (ts, status, power_state)
             VALUES ('2026-09-06T00:00:00.000Z', 'Full', 'not-a-state')",
            [],
        )
        .unwrap();

    assert_eq!(
        store.latest().unwrap().unwrap().power_state,
        PowerState::AcIdle
    );
}

#[test]
fn a_stored_power_state_wins_over_the_status_string() {
    let store = Store::open_in_memory(Database::Historical).unwrap();
    store
        .conn
        .execute(
            "INSERT INTO samples (ts, status, power_state)
             VALUES ('2026-09-06T00:00:00.000Z', 'Discharging', 'ac_idle')",
            [],
        )
        .unwrap();

    assert_eq!(
        store.latest().unwrap().unwrap().power_state,
        PowerState::AcIdle
    );
}

#[test]
fn null_measurements_remain_unknown_on_read() {
    let store = Store::open_in_memory(Database::Historical).unwrap();
    store
        .conn
        .execute(
            "INSERT INTO samples (ts, status) VALUES ('2026-09-06T00:00:00.000Z', 'Full')",
            [],
        )
        .unwrap();

    let row = store.latest().unwrap().unwrap();
    assert_eq!(row.estimated_cycle_count, None);
    assert_eq!(row.charge_pct, None);
    assert_eq!(row.energy_design_wh, None);
    assert_eq!(row.cycle_count, None);
    assert_eq!(row.battery_temp_c, None);
}

#[test]
fn the_two_databases_get_their_own_ladders() {
    let historical = Store::open_in_memory(Database::Historical).unwrap();
    let debug = Store::open_in_memory(Database::Debug).unwrap();

    let version = |store: &Store| -> u32 {
        store
            .conn
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap()
    };

    assert_eq!(version(&historical), 13);
    assert_eq!(version(&debug), 11);
}

#[test]
fn opening_creates_missing_parent_directories() {
    let tmp = tempfile::TempDir::new().unwrap();
    let path = tmp.path().join("nested/deeper/battery.db");

    let store = Store::open(&path, Database::Historical).unwrap();
    store
        .insert(&sample("2026-09-06T00:00:00.000Z", 50.0))
        .unwrap();

    assert!(path.exists());
    assert!(store.latest().unwrap().is_some());
}

#[test]
fn a_reopened_database_still_holds_its_rows() {
    let tmp = tempfile::TempDir::new().unwrap();
    let path = tmp.path().join("battery.db");

    {
        let store = Store::open(&path, Database::Historical).unwrap();
        store
            .insert(&sample("2026-09-06T00:00:00.000Z", 50.0))
            .unwrap();
        store.checkpoint().unwrap();
    }

    let reopened = Store::open(&path, Database::Historical).unwrap();
    assert_eq!(reopened.latest().unwrap().unwrap().charge_pct, Some(50.0));
}

#[test]
fn new_battery_context_and_partial_measurements_round_trip() {
    for database in [Database::Historical, Database::Debug] {
        let store = Store::open_in_memory(database).unwrap();
        let sample = Sample {
            ts: "2026-11-10T00:00:00.000Z".to_owned(),
            battery_id: Some("pack-A".to_owned()),
            battery_health: Some("Overheat".to_owned()),
            ac_online: Some(true),
            estimated_cycle_count: Some(2.5),
            ..Sample::default()
        };
        store.insert(&sample).unwrap();
        assert_eq!(store.latest().unwrap().unwrap(), sample);
        assert_eq!(store.cycles_for("pack-A").unwrap(), 2.5);
    }
}

#[test]
fn oneshot_keeps_unknown_identity_totals_nullable_until_known_pack_returns() {
    let store = Store::open_in_memory(Database::Debug).unwrap();
    let known = Sample {
        battery_id: Some("A".into()),
        estimated_cycle_count: Some(5.0),
        ..sample("known", 50.0)
    };
    store.insert(&known).unwrap();
    let mut unknown = Sample {
        battery_id: None,
        ..known.clone()
    };
    for _ in 0..2 {
        store.insert_integrating_cycles(&mut unknown).unwrap();
        assert_eq!(unknown.estimated_cycle_count, None);
        assert_eq!(store.latest().unwrap().unwrap().estimated_cycle_count, None);
    }
    let mut recovered = known;
    store.insert_integrating_cycles(&mut recovered).unwrap();
    assert_eq!(recovered.estimated_cycle_count, Some(5.0));
}

#[test]
fn ledger_reconciliation_does_not_add_an_overlapping_delta_twice() {
    let store = Store::open_in_memory(Database::Debug).unwrap();
    let known = Sample {
        battery_id: Some("A".into()),
        estimated_cycle_count: Some(8.0),
        ..sample("known", 50.0)
    };
    store.insert(&known).unwrap();
    // A stale writer cannot lower the row below the durable counter.
    let stale = Sample {
        estimated_cycle_count: Some(5.0),
        ..known.clone()
    };
    assert_eq!(store.insert(&stale).unwrap(), Some(8.0));
    let mut next = Sample {
        energy_wh: Some(known.energy_wh.unwrap() - 1.0),
        ..known.clone()
    };
    store.insert_integrating_cycles(&mut next).unwrap();
    assert!((next.estimated_cycle_count.unwrap() - (8.0 + 1.0 / 53.0)).abs() < 1e-9);
    assert_eq!(
        store.latest().unwrap().unwrap().estimated_cycle_count,
        next.estimated_cycle_count
    );
}

#[test]
fn legacy_missing_cycle_baselines_resume_after_identity_migration() {
    for database in [Database::Historical, Database::Debug] {
        let conn = Connection::open_in_memory().unwrap();
        let ladder = database.migrations();
        let identity = ladder
            .iter()
            .position(|step| step.name == "add_battery_id")
            .unwrap();
        migrate(&conn, &ladder[..identity]).unwrap();
        conn.execute_batch(
            "INSERT INTO samples (ts, status, energy_wh, energy_design_wh)
            VALUES ('legacy', 'Discharging', 40.0, 60.0);",
        )
        .unwrap();
        let store = Store::from_connection(conn, database).unwrap();
        assert_eq!(
            store.latest().unwrap().unwrap().estimated_cycle_count,
            Some(0.0)
        );
        let mut next = Sample {
            energy_wh: Some(39.0),
            energy_design_wh: Some(60.0),
            ..sample("after-upgrade", 50.0)
        };
        store.insert_integrating_cycles(&mut next).unwrap();
        assert!((next.estimated_cycle_count.unwrap() - 1.0 / 60.0).abs() < 1e-9);

        // A later NULL has the new uncertainty semantics. Startup must not
        // rewrite it, or a known pack's identity failure could restart at zero.
        let uncertain = Sample {
            estimated_cycle_count: None,
            ..next.clone()
        };
        store.insert(&uncertain).unwrap();
        migrate(&store.conn, database.migrations()).unwrap();
        assert_eq!(store.latest().unwrap().unwrap().estimated_cycle_count, None);
        next.energy_wh = Some(38.0);
        store.insert_integrating_cycles(&mut next).unwrap();
        assert_eq!(next.estimated_cycle_count, None);
    }
}

#[test]
fn recorded_version_reads_without_creating_or_migrating() {
    let tmp = tempfile::TempDir::new().unwrap();
    let path = tmp.path().join("battery.db");

    assert_eq!(recorded_version(&path).unwrap(), None);
    assert!(!path.exists(), "reading a version must not create the file");

    let older = Database::Historical.latest_version() - 1;
    {
        let conn = Connection::open(&path).unwrap();
        crate::migrations::migrate(&conn, &HISTORICAL_MIGRATIONS[..older as usize]).unwrap();
    }

    assert_eq!(recorded_version(&path).unwrap(), Some(older));
    assert!(needs_migration(&path, Database::Historical).unwrap());
    // Reading is not migrating.
    assert_eq!(recorded_version(&path).unwrap(), Some(older));

    Store::open(&path, Database::Historical).unwrap();
    assert!(!needs_migration(&path, Database::Historical).unwrap());
}

#[test]
fn a_missing_database_does_not_need_migration() {
    let tmp = tempfile::TempDir::new().unwrap();
    for database in [Database::Historical, Database::Debug] {
        assert!(!needs_migration(&tmp.path().join("absent.db"), database).unwrap());
    }
}
