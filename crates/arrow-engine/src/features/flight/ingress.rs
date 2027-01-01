//! Protocol 777 ability request. Clients request only the flying bit; all
//! authority, mode, speeds and current flags come from the server owner.
use arrow_game::{
    change::{PlannedTx, Reject, RejectCode},
    flight::{FlightToggleInput, plan_flight_toggle},
    types::{ConnGen, PlayerId, PlayerRead},
};
use arrow_protocol::{
    PacketReader, ProtocolResult, ServerboundPacket, packets::vanilla_play::PlayerAbilitiesC2S,
};

pub fn decode_flight(packet_id: i32, payload: &[u8]) -> ProtocolResult<Option<PlayerAbilitiesC2S>> {
    if packet_id != PlayerAbilitiesC2S::PACKET_ID {
        return Ok(None);
    }
    let packet = PlayerAbilitiesC2S::decode(&mut PacketReader::new(payload))?;
    packet.validate_request()?;
    Ok(Some(packet))
}

pub(super) fn plan(
    player: PlayerId,
    conn_gen: ConnGen,
    packet: PlayerAbilitiesC2S,
    view: &impl PlayerRead,
) -> Result<PlannedTx, Reject> {
    if view.player_conn_gen(player) != Some(conn_gen) {
        return Err(Reject::new(
            RejectCode::StalePrecondition,
            "flight request from inactive connection",
            None,
        ));
    }
    if packet.validate_request().is_err() {
        return Err(Reject::new(
            RejectCode::InvalidInput,
            "invalid client ability flags",
            None,
        ));
    }
    plan_flight_toggle(
        FlightToggleInput {
            player,
            conn_gen,
            want_flying: packet.is_flying(),
        },
        view,
    )
}
