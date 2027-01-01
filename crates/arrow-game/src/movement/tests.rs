use crate::change::{CommitOutcome, PreEventDecision, RejectCode, ResyncHint};
use crate::test_support::{MemoryPlayer, MemoryTxRunner};
use crate::types::{ConnGen, GameMode, PlayerId, Rotation, Vec3d};

use super::{FALL_FLYING_MAX_STEP_SQUARED, MoveInput, plan_move};

const PLAYER: PlayerId = PlayerId(7);
const CONNECTION: ConnGen = ConnGen(1);
const START: Vec3d = Vec3d {
    x: 0.0,
    y: 64.0,
    z: 0.0,
};
const START_ROT: Rotation = Rotation {
    yaw: 0.0,
    pitch: 0.0,
};

fn fixture(pos: Vec3d) -> MemoryTxRunner {
    let mut runner = MemoryTxRunner::default();
    runner.players.insert(
        PLAYER,
        MemoryPlayer::new(CONNECTION, pos, START_ROT, GameMode::Survival, false),
    );
    runner
}

fn movement(pos: Vec3d) -> MoveInput {
    MoveInput {
        player: PLAYER,
        conn_gen: CONNECTION,
        target_pos: pos,
        target_rot: Rotation {
            yaw: 45.0,
            pitch: -20.0,
        },
        on_ground: true,
    }
}

#[test]
fn valid_move_commits_position_rotation_and_ground() {
    let mut runner = fixture(START);
    let input = movement(Vec3d::new(3.0, 65.0, 4.0));
    let plan = plan_move(input, &runner.players).expect("valid move");
    let CommitOutcome::Applied(receipt) = runner.run(plan, PreEventDecision::Continue) else {
        panic!("valid move did not commit");
    };
    assert!(receipt.footprint().contains_player(PLAYER));
    let work = receipt.into_post_commit();
    assert!(work.dirty_players.contains(&PLAYER));
    let actual = runner.players.get(PLAYER).expect("player");
    assert_eq!(actual.position, input.target_pos);
    assert_eq!(actual.rotation, input.target_rot);
    assert!(actual.on_ground);
    let second = plan_move(input, &runner.players).expect("identical move");
    assert!(matches!(
        runner.run(second, PreEventDecision::Continue),
        CommitOutcome::Unchanged(_)
    ));
}

#[test]
fn nonfinite_move_is_rejected_with_position_resync() {
    let runner = fixture(START);
    let mut bad_yaw = movement(START);
    bad_yaw.target_rot.yaw = f32::NAN;
    let mut bad_pitch = movement(START);
    bad_pitch.target_rot.pitch = f32::INFINITY;
    for input in [
        movement(Vec3d::new(f64::NAN, 64.0, 0.0)),
        movement(Vec3d::new(0.0, f64::INFINITY, 0.0)),
        movement(Vec3d::new(0.0, 64.0, f64::NEG_INFINITY)),
        bad_yaw,
        bad_pitch,
    ] {
        let reject = plan_move(input, &runner.players).expect_err("invalid movement must reject");
        assert_eq!(reject.code, RejectCode::InvalidInput);
        assert_eq!(reject.resync, Some(ResyncHint::PlayerPosition(PLAYER)));
    }
    let actual = runner.players.get(PLAYER).expect("player");
    assert_eq!(actual.position, START);
    assert_eq!(actual.rotation, START_ROT);
    assert!(!actual.on_ground);
}

#[test]
fn out_of_bounds_move_is_rejected() {
    for (start, target) in [
        (
            Vec3d::new(30_000_000.0, 64.0, 0.0),
            Vec3d::new(30_000_000.5, 64.0, 0.0),
        ),
        (
            Vec3d::new(-30_000_000.0, 64.0, 0.0),
            Vec3d::new(-30_000_000.5, 64.0, 0.0),
        ),
        (
            Vec3d::new(0.0, 64.0, 30_000_000.0),
            Vec3d::new(0.0, 64.0, 30_000_000.5),
        ),
        (
            Vec3d::new(0.0, 20_000_000.0, 0.0),
            Vec3d::new(0.0, 20_000_000.5, 0.0),
        ),
        (
            Vec3d::new(0.0, -20_000_000.0, 0.0),
            Vec3d::new(0.0, -20_000_000.5, 0.0),
        ),
    ] {
        let runner = fixture(start);
        let reject =
            plan_move(movement(target), &runner.players).expect_err("outside player bounds");
        assert_eq!(reject.code, RejectCode::InvalidInput);
        assert_eq!(reject.resync, Some(ResyncHint::PlayerPosition(PLAYER)));
        assert_eq!(runner.players.get(PLAYER).expect("player").position, start);
    }
    // Movement is legal above build height within the player coordinate bounds.
    let mut runner = fixture(Vec3d::new(0.0, 319.5, 0.0));
    let input = movement(Vec3d::new(0.0, 322.0, 0.0));
    let plan = plan_move(input, &runner.players).expect("above build height is legal");
    assert!(matches!(
        runner.run(plan, PreEventDecision::Continue),
        CommitOutcome::Applied(_)
    ));
    assert_eq!(
        runner.players.get(PLAYER).expect("player").position,
        input.target_pos
    );
}

#[test]
fn oversized_step_is_rejected() {
    let mut runner = fixture(START);
    {
        let player = runner.players.get_mut(PLAYER).expect("player");
        player.allow_flight = true;
        player.flying = true;
    }
    // Ability flight is not fall-flying: the ordinary max remains 100 squared.
    let reject = plan_move(movement(Vec3d::new(11.0, 64.0, 0.0)), &runner.players)
        .expect_err("step too large");
    assert_eq!(reject.code, RejectCode::RuleViolation);
    assert_eq!(reject.resync, Some(ResyncHint::PlayerPosition(PLAYER)));
    assert_eq!(runner.players.get(PLAYER).expect("player").position, START);
    runner
        .players
        .get_mut(PLAYER)
        .expect("player")
        .max_single_step_squared = FALL_FLYING_MAX_STEP_SQUARED;
    let reject = plan_move(movement(Vec3d::new(18.0, 64.0, 0.0)), &runner.players)
        .expect_err("exceeds fall-flying threshold");
    assert_eq!(reject.code, RejectCode::RuleViolation);
    let input = movement(Vec3d::new(17.0, 64.0, 0.0));
    let plan = plan_move(input, &runner.players).expect("within configured threshold");
    assert!(matches!(
        runner.run(plan, PreEventDecision::Continue),
        CommitOutcome::Applied(_)
    ));
    assert_eq!(
        runner.players.get(PLAYER).expect("player").position,
        input.target_pos
    );
}

#[test]
fn stale_connection_move_does_not_apply() {
    let mut runner = fixture(START);
    let input = movement(Vec3d::new(1.0, 64.0, 0.0));
    let plan = plan_move(input, &runner.players).expect("original connection");
    runner.players.get_mut(PLAYER).expect("player").conn_gen = CONNECTION.next();
    let CommitOutcome::Rejected(reject) = runner.run(plan, PreEventDecision::Continue) else {
        panic!("stale plan committed to a replacement connection");
    };
    assert_eq!(reject.code, RejectCode::StalePrecondition);
    assert_eq!(reject.resync, Some(ResyncHint::PlayerPosition(PLAYER)));
    assert!(plan_move(input, &runner.players).is_err());
    let actual = runner.players.get(PLAYER).expect("player");
    assert_eq!(actual.position, START);
    assert_eq!(actual.rotation, START_ROT);
    assert!(!actual.on_ground);
}

#[test]
fn movement_wraps_yaw_clamps_pitch_and_preserves_normal_bits() {
    // The normal values include values that lose low bits if shifted by
    // 180 before taking a remainder, and signed zero/subnormal values.
    let negative_subnormal = f32::from_bits(0x8000_0001);
    let cases: [(f32, f32, f32, f32); 11] = [
        (45.123_45, -20.987_65, 45.123_45, -20.987_65),
        (-0.0, negative_subnormal, -0.0, negative_subnormal),
        (-180.0, 90.0, -180.0, 90.0),
        (180.0, -90.0, -180.0, -90.0),
        (540.0, 270.0, -180.0, -90.0),
        (-541.0, -270.0, 179.0, 90.0),
        (721.0, 181.0, 1.0, -90.0),
        (-721.0, -181.0, -1.0, 90.0),
        (1.0e30, -1.0e30, 120.0, -90.0),
        (-1.0e30, 1.0e30, -120.0, 90.0),
        (f32::MAX, -f32::MAX, 0.0, -0.0),
    ];
    for (yaw, pitch, expected_yaw, expected_pitch) in cases {
        let mut runner = fixture(START);
        let mut input = movement(Vec3d::new(1.0, 64.0, 0.0));
        input.target_rot = Rotation { yaw, pitch };
        let plan = plan_move(input, &runner.players).unwrap();
        assert!(matches!(
            runner.run(plan, PreEventDecision::Continue),
            CommitOutcome::Applied(_)
        ));
        let player = runner.players.get(PLAYER).unwrap();
        assert_eq!(player.position, input.target_pos);
        assert!(player.on_ground);
        assert_eq!(
            player.rotation.yaw.to_bits(),
            expected_yaw.to_bits(),
            "yaw {yaw}"
        );
        assert_eq!(
            player.rotation.pitch.to_bits(),
            expected_pitch.to_bits(),
            "pitch {pitch}"
        );
    }
}
