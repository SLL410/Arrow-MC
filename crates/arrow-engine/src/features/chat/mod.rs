//! N1 chat vertical slice: decode, authorize current session, dispatch the
//! actual SDK non-commit event, then publish only uncancelled text.
mod ingress;
#[cfg(test)]
mod tests;
pub use ingress::decode_chat;

use crate::{
    publish::{PublishError, PublishReport, PublishSink, Recipient, publish_system_chat},
    sdk::{SdkDispatch, SdkHost, SdkHostError, SnapshotSource},
    state::player::PlayerRecord,
};
use arrow_game::types::ConnGen;
use arrow_protocol::{
    NbtTag,
    packets::{chat_commands::ChatMessage, play::SystemChat},
};
use arrow_sdk::{ChatText, EventAction, PlayerChat, PlayerName, PlayerRef};

#[derive(Debug)]
pub enum ChatReject {
    StaleConnection,
    InvalidInput,
    UnsupportedSignedSession,
    OnlineSessionUnsupported,
    Sdk(SdkHostError),
}

/// The invoking owner must process returned SDK command batches in order,
/// even when the vanilla chat action is cancelled. Unconsumed publication
/// frames remain in the actual publisher report for ordered delivery.
#[must_use]
pub enum ChatOutcome {
    RouteCommand(String),
    Cancelled(SdkDispatch),
    Broadcast {
        sdk: SdkDispatch,
        publication: Result<PublishReport, PublishError>,
    },
    Rejected(ChatReject),
}

/// Narrow chat input resolved by the actual authenticated connection owner.
pub struct ChatInput<'a> {
    pub sender: &'a PlayerRecord,
    pub conn_gen: ConnGen,
    pub offline_login: bool,
    pub message: ChatMessage,
}

/// Normal unsigned/offline chat. Signed chain validation is not implemented
/// by this N1 slice; it explicitly rejects signed messages rather than treating
/// them as verified. The actual connection owner supplies the online recipients.
pub fn handle_chat(
    input: ChatInput<'_>,
    sdk: &mut SdkHost,
    snapshot: &dyn SnapshotSource,
    recipients: &[Recipient],
    sink: &mut impl PublishSink,
) -> ChatOutcome {
    let ChatInput {
        sender,
        conn_gen,
        offline_login,
        message,
    } = input;
    if sender.conn_gen() != conn_gen {
        return ChatOutcome::Rejected(ChatReject::StaleConnection);
    }
    // D-008: the engine's validated connection policy is required explicitly.
    // This slice cannot silently turn an online session into unsigned chat.
    if !offline_login {
        return ChatOutcome::Rejected(ChatReject::OnlineSessionUnsupported);
    }
    if message.signature.is_some() {
        return ChatOutcome::Rejected(ChatReject::UnsupportedSignedSession);
    }
    // Matches the checked wire decoder's length and fixed-bitset bounds, also
    // when called with a typed packet directly by another engine feature.
    if message.message.encode_utf16().count() > 256
        || message.message_count < 0
        || message.acknowledged[2] & 0xf0 != 0
        || message
            .message
            .chars()
            .any(|c| c == '\u{a7}' || c < '\u{20}' || c == '\u{7f}')
    {
        return ChatOutcome::Rejected(ChatReject::InvalidInput);
    }
    if let Some(command) = message.message.strip_prefix('/') {
        return ChatOutcome::RouteCommand(command.to_owned());
    }
    let Ok(name) = PlayerName::new(sender.name()) else {
        return ChatOutcome::Rejected(ChatReject::InvalidInput);
    };
    let Ok(text) = ChatText::new(message.message) else {
        return ChatOutcome::Rejected(ChatReject::InvalidInput);
    };
    let packet = SystemChat {
        content: NbtTag::text_literal(format!("<{}> {}", name.as_str(), text.as_str())),
        overlay: false,
    };
    let event = PlayerChat {
        player: PlayerRef::from_host(*sender.uuid().as_bytes(), conn_gen.0),
        name,
        message: text,
    };
    let dispatch = match sdk.dispatch_player_chat(event, snapshot) {
        Ok(dispatch) => dispatch,
        Err(error) => return ChatOutcome::Rejected(ChatReject::Sdk(error)),
    };
    if dispatch.action == EventAction::Cancel {
        return ChatOutcome::Cancelled(dispatch);
    }
    let publication = publish_system_chat(sink, recipients, &packet);
    ChatOutcome::Broadcast {
        sdk: dispatch,
        publication,
    }
}
