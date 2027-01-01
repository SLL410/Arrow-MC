use std::collections::BTreeSet;

use arrow_game::change::PreEventDecision;
use arrow_game::item::{ComponentPatchEntry, ItemStack, TextComponent};
use arrow_sdk::abi::{ItemStackSpec, NamespacedId, ShortText};
use arrow_sdk::{
    DATA_COMPONENT_COUNT, EventAction, EventPhase, HostCommandBatch, HostEvent, PlayerChat,
    PlayerJoin,
};

use super::{SdkHost, SdkHostError, SnapshotSource};
use crate::official::OfficialData;

/// R-274 PlayerInteractEvent action discriminants, independent of dig packet status.
pub const INTERACT_ACTION_LEFT_CLICK_BLOCK: u8 = 0;
pub const INTERACT_ACTION_RIGHT_CLICK_BLOCK: u8 = 1;
pub const INTERACT_ACTION_LEFT_CLICK_AIR: u8 = 2;
pub const INTERACT_ACTION_RIGHT_CLICK_AIR: u8 = 3;

/// Project the live held item into the SDK scalar DTO, not a replacement for
/// the native item or its full component patch. The feature owner supplies
/// the actual player/world references and typed protocol hand/face separately.
pub fn project_item_stack_spec(
    stack: Option<&ItemStack>,
    official: &OfficialData,
) -> Result<ItemStackSpec, SdkHostError> {
    let item_id = match stack {
        Some(stack) => stack.item,
        None => official
            .item_by_name("minecraft:air")
            .ok_or_else(|| SdkHostError::InvalidEvent("official air item is missing".into()))?,
    };
    let name = official
        .item_name(item_id)
        .ok_or_else(|| SdkHostError::InvalidEvent("unknown official item ID".into()))?;
    let item_id =
        NamespacedId::new(name).map_err(|error| SdkHostError::InvalidEvent(error.to_string()))?;
    let Some(stack) = stack else {
        return Ok(ItemStackSpec {
            item_id,
            count: 0,
            damage: 0,
            custom_name: None,
            component_count: 0,
        });
    };

    let count = u8::try_from(stack.count)
        .ok()
        .filter(|count| (1..=99).contains(count))
        .ok_or_else(|| SdkHostError::InvalidEvent("held item count outside 1..=99".into()))?;
    let components = &stack.components;
    let custom_name = match &components.custom_name {
        ComponentPatchEntry::Add(TextComponent::Plain(text)) => ShortText::new(text).ok(),
        ComponentPatchEntry::Add(TextComponent::Json(value)) => {
            ShortText::new(value.to_string()).ok()
        }
        ComponentPatchEntry::Inherit | ComponentPatchEntry::Remove => None,
    };
    // Each explicit typed patch entry, including removal, and each preserved
    // raw patch entry counts once; inherited official components do not count.
    let typed_count = [
        !matches!(&components.damage, ComponentPatchEntry::Inherit),
        !matches!(&components.max_damage, ComponentPatchEntry::Inherit),
        !matches!(&components.unbreakable, ComponentPatchEntry::Inherit),
        !matches!(&components.custom_name, ComponentPatchEntry::Inherit),
        !matches!(&components.enchantments, ComponentPatchEntry::Inherit),
    ]
    .into_iter()
    .filter(|explicit| *explicit)
    .count();
    let component_count = typed_count
        .checked_add(components.unknown_raw.len())
        .filter(|count| *count <= DATA_COMPONENT_COUNT)
        .and_then(|count| u16::try_from(count).ok())
        .ok_or_else(|| {
            SdkHostError::InvalidEvent("item component patch count exceeds SDK limit".into())
        })?;
    Ok(ItemStackSpec {
        item_id,
        count,
        damage: stack.damage(),
        custom_name,
        component_count,
    })
}

/// Undeclared plugin subscriptions retain the ABI's all-events default.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventSubscriptions {
    #[default]
    All,
    Only(BTreeSet<u16>),
}

impl EventSubscriptions {
    pub(super) fn includes(&self, opcode: u16) -> bool {
        match self {
            Self::All => true,
            Self::Only(opcodes) => opcodes.contains(&opcode),
        }
    }
}

#[derive(Debug)]
pub struct PluginCommands {
    pub plugin_id: String,
    pub batch: HostCommandBatch,
}

#[derive(Debug)]
pub struct CallbackFault {
    pub plugin_id: String,
    pub reason: String,
}

/// Callback output only: the owning feature/flow applies queued commands after
/// the event's original operation. No successful game effect is asserted here.
#[derive(Debug, Default)]
pub struct SdkDispatch {
    pub action: EventAction,
    pub batches: Vec<PluginCommands>,
    pub faults: Vec<CallbackFault>,
    pub invoked_callbacks: u32,
    pub monitor_rejected_commands: u64,
}

impl SdkDispatch {
    pub fn pre_event_decision(&self) -> PreEventDecision {
        match self.action {
            EventAction::Continue => PreEventDecision::Continue,
            EventAction::Cancel => PreEventDecision::Cancel,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Selection {
    Pre,
    Post,
    SettledJoin,
}

impl Selection {
    pub(super) fn includes(self, phase: EventPhase) -> bool {
        match self {
            Self::Pre => phase == EventPhase::PreCommit,
            Self::Post => phase != EventPhase::PreCommit,
            Self::SettledJoin => true,
        }
    }
}

impl SdkHost {
    /// Commit-driven BlockBreak, chained PlayerInteract, or direct PlayerChat
    /// pre-event. The actual typed payload comes from the feature owner; a
    /// string-only pre-event is insufficient.
    pub fn dispatch_pre_event(
        &mut self,
        event: &HostEvent,
        source: &dyn SnapshotSource,
    ) -> Result<SdkDispatch, SdkHostError> {
        if !matches!(
            event,
            HostEvent::BlockBreakEvent(_)
                | HostEvent::PlayerInteractEvent(_)
                | HostEvent::PlayerChat(_)
        ) {
            return Err(SdkHostError::UnsupportedEvent(event.opcode()));
        }
        self.dispatch(event, source, Selection::Pre)
    }

    /// Invoke exclusively from the receipt-driven post hook or the direct
    /// owner's settled chat boundary. Capture a fresh view; never relabel a
    /// precommit snapshot. Callback cancellation here cannot undo a commit.
    pub fn dispatch_post_event(
        &mut self,
        event: &HostEvent,
        source: &dyn SnapshotSource,
    ) -> Result<SdkDispatch, SdkHostError> {
        if !matches!(
            event,
            HostEvent::BlockBreakEvent(_) | HostEvent::PlayerChat(_)
        ) {
            return Err(SdkHostError::UnsupportedEvent(event.opcode()));
        }
        self.dispatch(event, source, Selection::Post)
    }

    /// The connection owner calls this after player admission. All eligible
    /// policies observe the settled, immutable join; join is not cancellable.
    pub fn dispatch_player_join(
        &mut self,
        event: PlayerJoin,
        source: &dyn SnapshotSource,
    ) -> Result<SdkDispatch, SdkHostError> {
        self.dispatch(
            &HostEvent::PlayerJoin(event),
            source,
            Selection::SettledJoin,
        )
    }

    /// Chat owner calls before broadcasting. The real SDK event is cancellable;
    /// the ABI has no text-replacement action, so no override is invented.
    pub fn dispatch_player_chat(
        &mut self,
        event: PlayerChat,
        source: &dyn SnapshotSource,
    ) -> Result<SdkDispatch, SdkHostError> {
        self.dispatch_pre_event(&HostEvent::PlayerChat(event), source)
    }
}
