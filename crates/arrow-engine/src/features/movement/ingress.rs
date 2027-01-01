//! Protocol 777 movement packet normalization. Actual input state is read
//! from the player owner, never a duplicate pose cache.
use arrow_game::{
    change::{PlannedTx, Reject, RejectCode},
    movement::{MoveInput, MovementRead, plan_move},
    types::{ConnGen, PlayerId, Rotation, Vec3d},
};
use arrow_protocol::{
    PacketReader, ProtocolError, ProtocolResult, ServerboundPacket,
    packets::play::{
        MovePlayerFlags, MovePlayerPos, MovePlayerPosRot, MovePlayerRot, MovePlayerStatusOnly,
    },
};

/// Typed, wire-decoded movement. The absent fields on partial packets must
/// be filled from the current authoritative player state.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MovementPacket {
    Position(MovePlayerPos),
    PositionRotation(MovePlayerPosRot),
    Rotation(MovePlayerRot),
    Status(MovePlayerStatusOnly),
}

pub fn decode_movement(packet_id: i32, payload: &[u8]) -> ProtocolResult<Option<MovementPacket>> {
    let mut reader = PacketReader::new(payload);
    let packet = match packet_id {
        MovePlayerPos::PACKET_ID => MovementPacket::Position(MovePlayerPos::decode(&mut reader)?),
        MovePlayerPosRot::PACKET_ID => {
            MovementPacket::PositionRotation(MovePlayerPosRot::decode(&mut reader)?)
        }
        MovePlayerRot::PACKET_ID => MovementPacket::Rotation(MovePlayerRot::decode(&mut reader)?),
        MovePlayerStatusOnly::PACKET_ID => {
            MovementPacket::Status(MovePlayerStatusOnly::decode(&mut reader)?)
        }
        _ => return Ok(None),
    };
    if !reader.is_empty() {
        return Err(ProtocolError::TrailingBytes {
            packet_id,
            remaining: reader.remaining(),
        });
    }
    Ok(Some(packet))
}

impl MovementPacket {
    fn fields(self) -> (Option<Vec3d>, Option<Rotation>, bool) {
        match self {
            Self::Position(p) => (
                Some(Vec3d::new(p.position.x, p.position.y, p.position.z)),
                None,
                p.flags.contains(MovePlayerFlags::ON_GROUND),
            ),
            Self::PositionRotation(p) => (
                Some(Vec3d::new(p.position.x, p.position.y, p.position.z)),
                Some(Rotation {
                    yaw: p.yaw,
                    pitch: p.pitch,
                }),
                p.flags.contains(MovePlayerFlags::ON_GROUND),
            ),
            Self::Rotation(p) => (
                None,
                Some(Rotation {
                    yaw: p.yaw,
                    pitch: p.pitch,
                }),
                p.flags.contains(MovePlayerFlags::ON_GROUND),
            ),
            Self::Status(p) => (None, None, p.flags.contains(MovePlayerFlags::ON_GROUND)),
        }
    }
}

/// Read only the player generation and any omitted movement fields, then
/// delegate validation and transaction planning to the pure game rule.
pub(super) fn plan(
    player: PlayerId,
    conn_gen: ConnGen,
    packet: MovementPacket,
    view: &impl MovementRead,
) -> Result<PlannedTx, Reject> {
    if view.player_conn_gen(player) != Some(conn_gen) {
        // A stale packet must not resync or alter a later connection.
        return Err(Reject::new(
            RejectCode::StalePrecondition,
            "movement from inactive connection",
            None,
        ));
    }
    let (position, rotation, on_ground) = packet.fields();
    let target_pos = position
        .or_else(|| view.player_position(player))
        .ok_or_else(|| {
            Reject::new(
                RejectCode::BackendRejected,
                "missing authoritative player position",
                None,
            )
        })?;
    let target_rot = rotation
        .or_else(|| view.player_rotation(player))
        .ok_or_else(|| {
            Reject::new(
                RejectCode::BackendRejected,
                "missing authoritative player rotation",
                None,
            )
        })?;
    plan_move(
        MoveInput {
            player,
            conn_gen,
            target_pos,
            target_rot,
            on_ground,
        },
        view,
    )
}
