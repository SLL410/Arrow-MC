use crate::change::{CommitOutcome, PreEventDecision, RejectCode, ResyncHint};
use crate::test_support::{MemoryPlayer, MemoryTxRunner};
use crate::types::{ConnGen, GameMode, PlayerId, Rotation, Vec3d};

use super::{FlightToggleInput, plan_flight_toggle};

const PLAYER: PlayerId = PlayerId(7);
const CONNECTION: ConnGen = ConnGen(1);

fn fixture(mode: GameMode, allow_flight: bool) -> MemoryTxRunner {
    let mut runner = MemoryTxRunner::default();
    runner.players.insert(
        PLAYER,
        MemoryPlayer::new(
            CONNECTION,
            Vec3d::new(0.0, 64.0, 0.0),
            Rotation {
                yaw: 0.0,
                pitch: 0.0,
            },
            mode,
            allow_flight,
        ),
    );
    runner
}

fn toggle(want_flying: bool) -> FlightToggleInput {
    FlightToggleInput {
        player: PLAYER,
        conn_gen: CONNECTION,
        want_flying,
    }
}

#[test]
fn creative_and_spectator_can_start_flying() {
    for mode in [GameMode::Creative, GameMode::Spectator] {
        let mut runner = fixture(mode, false);
        let plan = plan_flight_toggle(toggle(true), &runner.players).expect("mode permits flight");
        let CommitOutcome::Applied(receipt) = runner.run(plan, PreEventDecision::Continue) else {
            panic!("permitted flight did not commit");
        };
        assert!(receipt.footprint().contains_player(PLAYER));
        let actual = runner.players.get(PLAYER).expect("player");
        assert!(actual.flying);
        assert!(!actual.allow_flight, "toggle must not grant permission");
        assert_eq!(actual.mode, mode);
    }
}

#[test]
fn allowed_survival_can_start_flying() {
    let mut runner = fixture(GameMode::Survival, true);
    let plan = plan_flight_toggle(toggle(true), &runner.players).expect("explicit permission");
    assert!(matches!(
        runner.run(plan, PreEventDecision::Continue),
        CommitOutcome::Applied(_)
    ));
    let actual = runner.players.get(PLAYER).expect("player");
    assert!(actual.flying);
    assert!(actual.allow_flight);
}

#[test]
fn disallowed_survival_rejects_with_abilities_resync() {
    for mode in [GameMode::Survival, GameMode::Adventure] {
        let runner = fixture(mode, false);
        let reject =
            plan_flight_toggle(toggle(true), &runner.players).expect_err("unauthorized flight");
        assert_eq!(reject.code, RejectCode::PermissionDenied);
        assert_eq!(reject.resync, Some(ResyncHint::PlayerAbilities(PLAYER)));
        let actual = runner.players.get(PLAYER).expect("player");
        assert!(!actual.flying);
        assert!(!actual.allow_flight);
    }

    // The allowed plan predates a same-connection permission revocation.
    // An actual commit must revalidate the live ability precondition.
    let mut runner = fixture(GameMode::Survival, true);
    let plan = plan_flight_toggle(toggle(true), &runner.players).expect("initial permission");
    runner.players.get_mut(PLAYER).expect("player").allow_flight = false;
    let CommitOutcome::Rejected(reject) = runner.run(plan, PreEventDecision::Continue) else {
        panic!("revoked flight permission was resurrected by a stale plan");
    };
    assert_eq!(reject.code, RejectCode::StalePrecondition);
    assert_eq!(reject.resync, Some(ResyncHint::PlayerAbilities(PLAYER)));
    let actual = runner.players.get(PLAYER).expect("player");
    assert_eq!(actual.conn_gen, CONNECTION);
    assert!(!actual.allow_flight);
    assert!(!actual.flying);
}

#[test]
fn flight_can_stop_without_permission() {
    let mut runner = fixture(GameMode::Survival, false);
    runner.players.get_mut(PLAYER).expect("player").flying = true;
    let plan = plan_flight_toggle(toggle(false), &runner.players).expect("stop always allowed");
    assert!(matches!(
        runner.run(plan, PreEventDecision::Continue),
        CommitOutcome::Applied(_)
    ));
    let actual = runner.players.get(PLAYER).expect("player");
    assert!(!actual.flying);
    assert!(!actual.allow_flight);
}

#[test]
fn stale_connection_flight_does_not_apply() {
    let mut runner = fixture(GameMode::Survival, true);
    let plan = plan_flight_toggle(toggle(true), &runner.players).expect("original connection");
    runner.players.get_mut(PLAYER).expect("player").conn_gen = CONNECTION.next();
    let CommitOutcome::Rejected(reject) = runner.run(plan, PreEventDecision::Continue) else {
        panic!("stale plan committed to replacement connection");
    };
    assert_eq!(reject.code, RejectCode::StalePrecondition);
    assert_eq!(reject.resync, Some(ResyncHint::PlayerAbilities(PLAYER)));
    assert!(plan_flight_toggle(toggle(true), &runner.players).is_err());
    let actual = runner.players.get(PLAYER).expect("player");
    assert!(!actual.flying);
    assert!(actual.allow_flight);
}
