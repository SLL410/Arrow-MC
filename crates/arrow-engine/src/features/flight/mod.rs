//! Flight vertical slice: server-authoritative permission and generation,
//! pure planner, common transaction flow, actual ability resynchronization.
mod ingress;
#[cfg(test)]
mod tests;
pub use ingress::decode_flight;

use crate::{
    flow::{CommitExecutor, FlowOutcome, FlowRunner, PostEventHook, PreEventHook},
    publish::{PublishError, PublishReport, PublishSink, Recipient, publish_abilities},
    state::player::PlayerRecord,
};
use arrow_game::types::{ConnGen, GameMode, PlayerId};
use arrow_protocol::packets::{
    play::{PlayerAbilities, PlayerAbilityFlags},
    vanilla_play::PlayerAbilitiesC2S,
};

/// Plan against the actual current authority and execute immediately through
/// the generic flow. The pure rule's PlayerAbilitiesAre precondition remains
/// part of the sealed transaction.
pub fn handle_flight<H: PreEventHook + PostEventHook>(
    player: PlayerId,
    conn_gen: ConnGen,
    packet: PlayerAbilitiesC2S,
    executor: &mut CommitExecutor<'_>,
    hooks: &mut H,
) -> FlowOutcome {
    let plan = ingress::plan(player, conn_gen, packet, executor.read().players);
    FlowRunner::run(executor, plan, hooks)
}

#[derive(Debug)]
pub enum FlightPublishError {
    StaleRecipient,
    Publish(PublishError),
}

/// Publish current server-authoritative flight and allow-flight flags after
/// a successful change OR a rejected prediction. Never echo user flags.
pub fn publish_current_abilities(
    player: PlayerId,
    expected_conn_gen: ConnGen,
    record: &PlayerRecord,
    recipient: Recipient,
    sink: &mut impl PublishSink,
) -> Result<PublishReport, FlightPublishError> {
    if record.conn_gen() != expected_conn_gen
        || recipient.player != player
        || recipient.conn_gen != expected_conn_gen
    {
        return Err(FlightPublishError::StaleRecipient);
    }
    // D-008: N1/N2 uses the official defaults until a speed owner exists.
    // Creative/spectator authority comes from the actual current game mode.
    let mode = record.mode();
    let mut flags = PlayerAbilityFlags::empty();
    flags.set(
        PlayerAbilityFlags::INVULNERABLE,
        matches!(mode, GameMode::Creative | GameMode::Spectator),
    );
    flags.set(
        PlayerAbilityFlags::CREATIVE_MODE,
        mode == GameMode::Creative,
    );
    flags.set(PlayerAbilityFlags::ALLOW_FLYING, record.allow_flight());
    flags.set(PlayerAbilityFlags::FLYING, record.flying());
    let packet = PlayerAbilities {
        flags,
        ..PlayerAbilities::default()
    };
    publish_abilities(sink, &[recipient], &packet).map_err(FlightPublishError::Publish)
}
