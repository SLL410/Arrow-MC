use super::*;
use crate::generated::registries::data_component_type;
use crate::packets::play::InteractionHand;
use crate::packets::{ClientboundPacket, ServerboundPacket};
use crate::types::{BlockPos, Identifier, PacketReader, ProtocolError, write_varint};
use bytes::{BufMut, Bytes, BytesMut};
use glam::DVec3;
use std::collections::BTreeMap;
use uuid::Uuid;

fn id(s: &str) -> Identifier {
    Identifier::parse(s).unwrap()
}

fn nbt(b: &'static [u8]) -> NetworkNbt {
    NetworkNbt::from_unnamed_bytes(Bytes::from_static(b)).unwrap()
}

fn text() -> NetworkNbt {
    nbt(&[8, 0, 2, b'h', b'i'])
}

fn compound() -> NetworkNbt {
    nbt(&[10, 3, 0, 1, b'x', 0, 0, 0, 7, 0])
}

fn all_components() -> Vec<DataComponent> {
    vec![
        DataComponent::CustomData(compound()),
        DataComponent::MaxStackSize(64),
        DataComponent::CustomName(text()),
        DataComponent::ItemName(text()),
        DataComponent::ItemModel(id("minecraft:custom/model")),
        DataComponent::Lore(vec![text(), nbt(&[9, 8, 0, 0, 0, 1, 0, 1, b'z'])]),
        DataComponent::Enchantments(vec![(1, 3), (128, 5)]),
        DataComponent::Unbreakable,
        DataComponent::CustomModelData(CustomModelData {
            floats: vec![1.5, -2.0],
            flags: vec![true, false],
            strings: vec!["hello".into(), "노래".into()],
            colors: vec![0x0012_3456, -1],
        }),
        DataComponent::TooltipDisplay(TooltipDisplay {
            hide_tooltip: true,
            hidden_components: vec![4, 6, 72],
        }),
        DataComponent::EnchantmentGlintOverride(false),
        DataComponent::Tool(Tool {
            rules: vec![
                ToolRule {
                    blocks: HolderSet::Tag(id("minecraft:mineable/pickaxe")),
                    speed: Some(4.0),
                    correct_for_drops: Some(true),
                },
                ToolRule {
                    blocks: HolderSet::Direct(vec![2, 129]),
                    speed: None,
                    correct_for_drops: Some(false),
                },
                ToolRule {
                    blocks: HolderSet::Direct(vec![]),
                    speed: Some(0.5),
                    correct_for_drops: None,
                },
            ],
            default_mining_speed: 1.0,
            damage_per_block: 1,
            can_destroy_blocks_in_creative: false,
        }),
        DataComponent::Equippable(Equippable {
            slot: 5,
            equip_sound: SoundHolder::Registry(0),
            asset_id: Some(id("minecraft:diamond")),
            camera_overlay: None,
            allowed_entities: Some(HolderSet::Direct(vec![10, 20])),
            dispensable: true,
            swappable: false,
            damage_on_hurt: true,
            equip_on_interact: false,
            can_be_sheared: true,
            shearing_sound: SoundHolder::Inline {
                name: id("minecraft:entity.sheep.shear"),
                fixed_range: Some(16.0),
            },
        }),
        DataComponent::DyedColor(0x12_3456),
        DataComponent::Profile(ResolvableProfile {
            data: ResolvableProfileData::Dynamic {
                name: Some("TestPlayer".into()),
                id: Some(Uuid::from_u128(1)),
                properties: vec![
                    ProfileProperty {
                        name: "textures".into(),
                        value: "opaque".into(),
                        signature: Some("opaque-signature".into()),
                    },
                    ProfileProperty {
                        name: "p".into(),
                        value: "v".into(),
                        signature: None,
                    },
                ],
            },
            skin_patch: PlayerSkinPatch {
                body: Some(id("minecraft:entity/player/wide/steve")),
                cape: None,
                elytra: None,
                model: Some(PlayerModelType::Slim),
            },
        }),
    ]
}

fn stack() -> ItemStack {
    ItemStack::Present {
        count: 17,
        item_id: 300,
        patch: DataComponentPatch {
            added: all_components(),
            removed: vec![8, 95],
        },
    }
}

fn hashed() -> HashedStack {
    HashedStack::Present {
        item_id: 300,
        count: 17,
        added_hashes: vec![(0, -1), (72, 0x1234_5678)],
        removed: vec![4, 8],
    }
}

#[test]
fn all_fifteen_components_and_static_dynamic_profile_roundtrip() {
    let components = all_components();
    assert_eq!(
        components.iter().map(DataComponent::id).collect::<Vec<_>>(),
        vec![0, 1, 6, 9, 10, 11, 13, 4, 17, 18, 21, 28, 32, 47, 72]
    );
    for component in components {
        let patch = DataComponentPatch {
            added: vec![component],
            removed: vec![120],
        };
        let mut body = BytesMut::new();
        patch.encode(&mut body).unwrap();
        assert_eq!(DataComponentPatch::decode_exact(&body).unwrap(), patch);
    }
    // Static GameProfile branch (`Either.left`) + Wide skin model (`false`)
    let static_prof = ResolvableProfile {
        data: ResolvableProfileData::Static {
            id: Uuid::from_u128(42),
            name: "Steve".into(),
            properties: vec![],
        },
        skin_patch: PlayerSkinPatch {
            body: None,
            cape: Some(id("minecraft:cape/test")),
            elytra: None,
            model: Some(PlayerModelType::Wide),
        },
    };
    let mut pb = BytesMut::new();
    static_prof.write(&mut pb).unwrap();
    assert_eq!(pb[0], 1); // Left branch
    assert_eq!(
        ResolvableProfile::read(&mut PacketReader::new(&pb)).unwrap(),
        static_prof
    );

    for item in [ItemStack::Empty, stack()] {
        let mut body = BytesMut::new();
        item.encode(&mut body).unwrap();
        assert_eq!(ItemStack::decode_exact(&body).unwrap(), item);
    }

    // ItemStackTemplate order: item_id first, count second, patch third.
    let tmpl = ItemStackTemplate {
        item_id: 5,
        count: 3,
        patch: DataComponentPatch::default(),
    };
    let mut tb = BytesMut::new();
    tmpl.write(&mut tb).unwrap();
    assert_eq!(&tb[..], &[5, 3, 0, 0]);
    assert_eq!(
        ItemStackTemplate::read(&mut PacketReader::new(&tb)).unwrap(),
        tmpl
    );
}

#[test]
fn clientbound_and_serverbound_inventory_and_interaction_packets() {
    assert_eq!(OpenScreen::PACKET_ID, 60);
    assert_eq!(ContainerSetContent::PACKET_ID, 18);
    assert_eq!(ContainerSetSlot::PACKET_ID, 20);
    assert_eq!(ContainerSetData::PACKET_ID, 19);
    assert_eq!(ContainerCloseS2C::PACKET_ID, 17);
    assert_eq!(SetHeldSlot::PACKET_ID, 107);
    assert_eq!(SetEquipment::PACKET_ID, 104);
    assert_eq!(ContainerClickC2S::PACKET_ID, 18);
    assert_eq!(ContainerCloseC2S::PACKET_ID, 19);
    assert_eq!(SetCarriedItemC2S::PACKET_ID, 54);
    assert_eq!(UseItem::PACKET_ID, 67);
    assert_eq!(Interact::PACKET_ID, 26);
    assert_eq!(Attack::PACKET_ID, 1);

    let mut buf = BytesMut::new();
    let os = OpenScreen {
        container_id: 300,
        menu_type: 4,
        title: text(),
    };
    os.encode(&mut buf).unwrap();
    assert_eq!(
        OpenScreen::decode_body(&mut PacketReader::new(&buf)).unwrap(),
        os
    );

    buf.clear();
    let csc = ContainerSetContent {
        container_id: 300,
        state_id: 129,
        items: vec![ItemStack::Empty, stack()],
        carried_item: stack(),
    };
    csc.encode(&mut buf).unwrap();
    assert_eq!(
        ContainerSetContent::decode_body(&mut PacketReader::new(&buf)).unwrap(),
        csc
    );

    buf.clear();
    let css = ContainerSetSlot {
        container_id: -1,
        state_id: 7,
        slot: -1,
        item: ItemStack::Empty,
    };
    css.encode(&mut buf).unwrap();
    assert_eq!(
        ContainerSetSlot::decode_body(&mut PacketReader::new(&buf)).unwrap(),
        css
    );

    buf.clear();
    let eq = SetEquipment {
        entity_id: 1,
        equipment: vec![
            EquipmentEntry {
                slot: 0,
                item: ItemStack::Empty,
            },
            EquipmentEntry {
                slot: 7,
                item: ItemStack::Empty,
            },
        ],
    };
    eq.encode(&mut buf).unwrap();
    assert_eq!(&buf[..], &[1, 0x80, 0, 7, 0]);
    assert_eq!(
        SetEquipment::decode_body(&mut PacketReader::new(&buf)).unwrap(),
        eq
    );

    buf.clear();
    let click = ContainerClickC2S {
        container_id: 300,
        state_id: 129,
        slot: -999,
        button: -1,
        click_type: ClickType::Pickup,
        changed_slots: vec![
            ChangedSlot {
                slot: 1,
                stack: hashed(),
            },
            ChangedSlot {
                slot: 2,
                stack: HashedStack::Empty,
            },
        ],
        carried_item: hashed(),
    };
    click.encode_body(&mut buf).unwrap();
    assert_eq!(
        ContainerClickC2S::decode(&mut PacketReader::new(&buf)).unwrap(),
        click
    );

    buf.clear();
    let ui = UseItem {
        hand: InteractionHand::OffHand,
        sequence: 7,
        yaw: 90.0,
        pitch: -15.0,
    };
    ui.encode_body(&mut buf).unwrap();
    assert_eq!(UseItem::decode(&mut PacketReader::new(&buf)).unwrap(), ui);

    buf.clear();
    let inter = Interact {
        entity_id: 55,
        hand: InteractionHand::MainHand,
        location: DVec3::ZERO,
        using_secondary_action: true,
    };
    inter.encode_body(&mut buf).unwrap();
    assert_eq!(
        Interact::decode(&mut PacketReader::new(&buf)).unwrap(),
        inter
    );

    buf.clear();
    let atk = Attack { entity_id: 55 };
    atk.encode_body(&mut buf).unwrap();
    assert_eq!(Attack::decode(&mut PacketReader::new(&buf)).unwrap(), atk);
}

fn all_122_components() -> Vec<DataComponent> {
    let tmpl = ItemStackTemplate {
        item_id: 1,
        count: 2,
        patch: DataComponentPatch::default(),
    };
    let txt = TextComponent::literal("hello");
    let sound = SoundHolder::Registry(0);
    let holder_set = HolderSet::Tag(id("minecraft:planks"));
    let mut block_state = BTreeMap::new();
    block_state.insert("facing".into(), "north".into());
    let mut debug_props = BTreeMap::new();
    debug_props.insert(id("minecraft:light"), "level".into());
    let mut map_decs = BTreeMap::new();
    map_decs.insert(
        JavaString::from_text("home"),
        MapDecoration {
            kind: id("minecraft:frame"),
            x: 12.5,
            z: -4.25,
            rotation: 90.0,
        },
    );
    let mut nbt_pred_map = BTreeMap::new();
    nbt_pred_map.insert(JavaString::from_text("flag"), DfuNbt::Int(7));
    let effect = PotionEffect {
        effect: MobEffectRef::new(1).unwrap(),
        details: MobEffectDetails {
            amplifier: 0,
            duration: 200,
            ambient: false,
            show_particles: true,
            show_icon: true,
            hidden_effect: None,
        },
    };
    let firework = FireworkExplosion {
        shape: FireworkShape::Star,
        colors: vec![0x00FF_0000],
        fade_colors: vec![0x0000_00FF],
        has_trail: true,
        has_twinkle: false,
    };
    let block_pred = BlockPredicate {
        blocks: Some(HolderSet::Direct(vec![1, 2])),
        state: Some(StatePropertiesPredicate {
            properties: vec![PropertyMatcher {
                name: "level".into(),
                value: PropertyValueMatcher::Exact("15".into()),
            }],
        }),
        nbt: Some(ComponentNbtPredicate { tag: nbt_pred_map }),
        components: DataComponentMatchers {
            exact: DataComponentExactPredicate {
                components: vec![DataComponent::MaxStackSize(16)],
            },
            partial: vec![
                ComponentPredicate::Damage {
                    durability: IntBounds {
                        min: Some(1),
                        max: Some(10),
                    },
                    damage: IntBounds::default(),
                },
                ComponentPredicate::AnyValue(0),
            ],
        },
    };
    let lock_pred = ItemPredicate {
        items: Some(NamedHolderSet::Direct(vec![id("minecraft:tripwire_hook")])),
        count: IntBounds {
            min: Some(1),
            max: Some(1),
        },
        components: vec![PersistentComponentValue::Damage(3)],
        predicates: vec![
            ComponentPredicate::AnyValue(component_ids::CUSTOM_NAME),
            ComponentPredicate::Damage {
                durability: IntBounds {
                    min: Some(1),
                    max: None,
                },
                damage: IntBounds::default(),
            },
        ],
    };
    let mut list = all_components();
    list.extend(vec![
        DataComponent::MaxDamage(250),
        DataComponent::Damage(12),
        DataComponent::UseEffects(UseEffects {
            can_sprint: true,
            interact_vibrations: false,
            speed_multiplier: 0.75,
        }),
        DataComponent::MinimumAttackCharge(0.5),
        DataComponent::DamageType(DamageTypeRef::new(0).unwrap()),
        DataComponent::Rarity(ItemRarity::Rare),
        DataComponent::CanPlaceOn(AdventureModePredicate {
            predicates: vec![block_pred.clone()],
        }),
        DataComponent::CanBreak(AdventureModePredicate {
            predicates: vec![block_pred],
        }),
        DataComponent::AttributeModifiers(vec![AttributeModifierEntry {
            attribute: AttributeRef::new(0).unwrap(),
            modifier: AttributeModifier {
                id: id("minecraft:base_attack_damage"),
                amount: 6.0,
                operation: AttributeOperation::AddValue,
            },
            slot: EquipmentSlotGroup::MainHand,
            display: AttributeDisplay::Override(Box::new(txt.clone())),
        }]),
        DataComponent::RepairCost(3),
        DataComponent::CreativeSlotLock,
        DataComponent::IntangibleProjectile,
        DataComponent::Food(FoodProperties {
            nutrition: 4,
            saturation: 2.4,
            can_always_eat: true,
        }),
        DataComponent::Consumable(Consumable {
            consume_seconds: 1.6,
            animation: ItemUseAnimation::Eat,
            sound: sound.clone(),
            has_consume_particles: true,
            on_consume_effects: vec![ConsumeEffect::ClearAllEffects],
        }),
        DataComponent::UseRemainder(Box::new(tmpl.clone())),
        DataComponent::UseCooldown(UseCooldown {
            seconds: 2.5,
            cooldown_group: Some(id("minecraft:pearl")),
        }),
        DataComponent::DamageResistant(holder_set.clone()),
        DataComponent::Weapon(Weapon {
            item_damage_per_attack: 1,
            disable_blocking_for_seconds: 5.0,
        }),
        DataComponent::AttackRange(AttackRange {
            min_reach: 0.0,
            max_reach: 3.0,
            min_creative_reach: 0.0,
            max_creative_reach: 5.0,
            hitbox_margin: 0.3,
            mob_factor: 1.0,
        }),
        DataComponent::Enchantable(15),
        DataComponent::Repairable(holder_set.clone()),
        DataComponent::Glider,
        DataComponent::TooltipStyle(id("minecraft:custom")),
        DataComponent::DeathProtection(vec![ConsumeEffect::ApplyEffects {
            effects: vec![effect.clone()],
            probability: 1.0,
        }]),
        DataComponent::BlocksAttacks(BlocksAttacks {
            block_delay_seconds: 0.25,
            disable_cooldown_scale: 1.0,
            damage_reductions: vec![DamageReduction {
                horizontal_blocking_angle: 90.0,
                damage_type: Some(holder_set.clone()),
                base: 0.0,
                factor: 1.0,
            }],
            item_damage: ItemDamageFunction {
                threshold: 3.0,
                base: 1.0,
                factor: 1.0,
            },
            bypassed_by: None,
            block_sound: Some(sound.clone()),
            disable_sound: None,
        }),
        DataComponent::PiercingWeapon(PiercingWeapon {
            deals_knockback: true,
            dismounts: false,
            sound: Some(sound.clone()),
            hit_sound: None,
        }),
        DataComponent::KineticWeapon(KineticWeapon {
            contact_cooldown_ticks: 10,
            delay_ticks: 2,
            dismount_conditions: Some(KineticCondition {
                max_duration_ticks: 20,
                min_speed: 1.0,
                min_relative_speed: 0.5,
            }),
            knockback_conditions: None,
            damage_conditions: None,
            forward_movement: 0.2,
            damage_multiplier: 1.5,
            sound: None,
            hit_sound: Some(sound.clone()),
        }),
        DataComponent::AttackAnimation(SwingAnimation {
            animation: SwingAnimationType::Whack,
            duration: 6,
        }),
        DataComponent::InteractAnimation(SwingAnimation {
            animation: SwingAnimationType::Stab,
            duration: 4,
        }),
        DataComponent::AdditionalTradeCost(-2),
        DataComponent::BlockTransformer(BlockTransformerRef::new(0).unwrap()),
        DataComponent::VillagerFood(3),
        DataComponent::StoredEnchantments(vec![(2, 4)]),
        DataComponent::Dye(DyeColor::Cyan),
        DataComponent::MapId(42),
        DataComponent::MapDecorations(MapDecorations { entries: map_decs }),
        DataComponent::MapPostProcessing(MapPostProcessing::Scale),
        DataComponent::ChargedProjectiles(vec![tmpl.clone()]),
        DataComponent::BundleContents(vec![tmpl.clone()]),
        DataComponent::PotionContents(PotionContents {
            potion: Some(PotionRef::new(0).unwrap()),
            custom_color: Some(0x0011_2233),
            custom_effects: vec![effect],
            custom_name: Some("brew".into()),
        }),
        DataComponent::PotionDurationScale(0.5),
        DataComponent::SuspiciousStewEffects(vec![StewEffect {
            effect: MobEffectRef::new(1).unwrap(),
            duration: 160,
        }]),
        DataComponent::WritableBookContent(vec![FilterableString {
            raw: "page1".into(),
            filtered: None,
        }]),
        DataComponent::WrittenBookContent(WrittenBookContent {
            title: FilterableString {
                raw: "Book".into(),
                filtered: None,
            },
            author: "Alex".into(),
            generation: 1,
            pages: vec![FilterableComponent {
                raw: txt.clone(),
                filtered: Some(txt.clone()),
            }],
            resolved: true,
        }),
        DataComponent::Trim(ArmorTrim {
            material: RegistryHolder::Direct(TrimMaterial {
                palette_id: id("minecraft:amethyst"),
                description: txt.clone(),
            }),
            pattern: RegistryHolder::Direct(TrimPattern {
                asset_id: id("minecraft:coast"),
                description: txt.clone(),
                decal: false,
            }),
        }),
        DataComponent::DebugStickState(DebugStickState {
            properties: debug_props,
        }),
        DataComponent::EntityData(EntityData {
            kind: EntityTypeRef::new(1).unwrap(),
            tag: compound(),
        }),
        DataComponent::BucketEntityData(compound()),
        DataComponent::BlockEntityData(BlockEntityData {
            kind: BlockEntityTypeRef::new(1).unwrap(),
            tag: compound(),
        }),
        DataComponent::Instrument(RegistryHolder::Direct(Instrument {
            sound_event: sound.clone(),
            use_duration: 7.0,
            range: 256.0,
            durability_damage: 1,
            description: txt.clone(),
        })),
        DataComponent::ProvidesTrimMaterial(RegistryHolder::Reference(2)),
        DataComponent::OminousBottleAmplifier(4),
        DataComponent::JukeboxPlayable(RegistryHolder::Direct(JukeboxSong {
            sound_event: sound.clone(),
            description: txt.clone(),
            length_in_seconds: 178.0,
            comparator_output: 13,
        })),
        DataComponent::ProvidesBannerPatterns(holder_set.clone()),
        DataComponent::Recipes(vec![id("minecraft:oak_planks")]),
        DataComponent::LodestoneTracker(LodestoneTracker {
            target: Some(GlobalPos {
                dimension: id("minecraft:overworld"),
                pos: BlockPos::new(1, 64, -2),
            }),
            tracked: true,
        }),
        DataComponent::FireworkExplosion(firework.clone()),
        DataComponent::Fireworks(Fireworks {
            flight_duration: 2,
            explosions: vec![firework],
        }),
        DataComponent::NoteBlockSound(id("minecraft:entity.creeper.primed")),
        DataComponent::BannerPatterns(vec![BannerPatternLayer {
            pattern: RegistryHolder::Reference(0),
            color: DyeColor::Red,
        }]),
        DataComponent::BaseColor(DyeColor::Blue),
        DataComponent::PotDecorations(PotDecorations {
            back: Some(tmpl.clone()),
            left: None,
            right: None,
            front: Some(tmpl.clone()),
        }),
        DataComponent::Container(vec![Some(tmpl.clone()), None]),
        DataComponent::BlockState(block_state),
        DataComponent::Bees(vec![BeeOccupant {
            entity_data: EntityData {
                kind: EntityTypeRef::new(1).unwrap(),
                tag: compound(),
            },
            ticks_in_hive: 100,
            min_ticks_in_hive: 2400,
        }]),
        DataComponent::SulfurCubeContent(Box::new(tmpl)),
        DataComponent::Lock(LockCode(lock_pred)),
        DataComponent::ContainerLoot(SeededContainerLoot {
            loot_table: id("minecraft:chests/simple_dungeon"),
            seed: 12345,
        }),
        DataComponent::BreakSound(sound),
        DataComponent::Compostable(ResolvableInt::Constant(30)),
        DataComponent::CookingFuel(CookingFuel {
            burn_time: ResolvableInt::Constant(200),
            speed_multiplier: ResolvableFloat::Constant(1.0),
        }),
        DataComponent::BrewingFuel(BrewingFuel {
            uses: ResolvableInt::Reference(id("minecraft:blaze")),
            speed_multiplier: ResolvableFloat::Reference(id("minecraft:fast")),
        }),
        DataComponent::MobVisibility(MobVisibility {
            targeting_entity_types: holder_set,
            visibility: 0.5,
        }),
        DataComponent::VillagerVariant(VillagerTypeRef::new(0).unwrap()),
        DataComponent::WolfVariant(WolfVariantRef::new(0).unwrap()),
        DataComponent::WolfSoundVariant(WolfSoundVariantRef::new(0).unwrap()),
        DataComponent::WolfCollar(DyeColor::Red),
        DataComponent::FoxVariant(FoxVariant::Snow),
        DataComponent::SalmonSize(SalmonSize::Large),
        DataComponent::ParrotVariant(ParrotVariant::Blue),
        DataComponent::TropicalFishPattern(TropicalFishPattern::Betty),
        DataComponent::TropicalFishBaseColor(DyeColor::Orange),
        DataComponent::TropicalFishPatternColor(DyeColor::White),
        DataComponent::MooshroomVariant(MooshroomVariant::Brown),
        DataComponent::RabbitVariant(RabbitVariant::Evil),
        DataComponent::PigVariant(PigVariantRef::new(0).unwrap()),
        DataComponent::PigSoundVariant(PigSoundVariantRef::new(0).unwrap()),
        DataComponent::CowVariant(CowVariantRef::new(0).unwrap()),
        DataComponent::CowSoundVariant(CowSoundVariantRef::new(0).unwrap()),
        DataComponent::ChickenVariant(ChickenVariantRef::new(0).unwrap()),
        DataComponent::ChickenSoundVariant(ChickenSoundVariantRef::new(0).unwrap()),
        DataComponent::ZombieNautilusVariant(ZombieNautilusVariantRef::new(0).unwrap()),
        DataComponent::FrogVariant(FrogVariantRef::new(0).unwrap()),
        DataComponent::HorseVariant(HorseVariant::Black),
        DataComponent::PaintingVariant(RegistryHolder::Direct(PaintingVariant {
            width: 2,
            height: 1,
            asset_id: id("minecraft:kebab"),
            title: Some(txt.clone()),
            author: None,
        })),
        DataComponent::LlamaVariant(LlamaVariant::White),
        DataComponent::AxolotlVariant(AxolotlVariant::Blue),
        DataComponent::CatVariant(CatVariantRef::new(0).unwrap()),
        DataComponent::CatSoundVariant(CatSoundVariantRef::new(0).unwrap()),
        DataComponent::CatCollar(DyeColor::Lime),
        DataComponent::SheepColor(DyeColor::Pink),
        DataComponent::ShulkerColor(DyeColor::Purple),
        DataComponent::ProvidesPotteryPattern(PotteryPatternRef::new(0).unwrap()),
        DataComponent::SignTextFront(SignText {
            messages: [txt.clone(), txt.clone(), txt.clone(), txt.clone()],
            filtered_messages: Some([txt.clone(), txt.clone(), txt.clone(), txt.clone()]),
            color: DyeColor::Black,
            has_glowing_text: true,
        }),
        DataComponent::SignTextBack(SignText {
            messages: [txt.clone(), txt.clone(), txt.clone(), txt],
            filtered_messages: None,
            color: DyeColor::White,
            has_glowing_text: false,
        }),
        DataComponent::Waxed,
        DataComponent::CushionColor(DyeColor::Yellow),
    ]);
    list
}

#[test]
fn all_122_data_components_wire_roundtrip() {
    let components = all_122_components();
    assert_eq!(components.len(), 122);
    let mut ids: Vec<i32> = components.iter().map(DataComponent::id).collect();
    ids.sort_unstable();
    assert_eq!(ids, (0..=121).collect::<Vec<_>>());
    for component in components {
        let mut body = BytesMut::new();
        component.write_typed(&mut body).unwrap();
        let decoded = DataComponent::decode_typed_exact(&body).unwrap();
        assert_eq!(decoded, component, "component id {}", component.id());
    }
}

#[test]
fn component_predicate_either_wire_bytes_and_persistent_any_value() {
    // Concrete predicate (Either.left => 0x01 + VarInt(0..=14) + DFU NBT)
    let concrete = ComponentPredicate::Damage {
        durability: IntBounds::default(),
        damage: IntBounds::default(),
    };
    let mut concrete_bytes = BytesMut::new();
    concrete.write_at(&mut concrete_bytes, 0).unwrap();
    assert_eq!(&concrete_bytes[..], &[0x01, 0x00, 0x0A, 0x00]);
    let mut r = PacketReader::new(&concrete_bytes);
    assert_eq!(ComponentPredicate::read_at(&mut r, 0).unwrap(), concrete);
    assert!(r.is_empty());

    // AnyValue presence predicate (Either.right => 0x00 + VarInt(0..=121) + DFU NBT {})
    let any_custom_data = ComponentPredicate::AnyValue(0);
    let mut any_bytes = BytesMut::new();
    any_custom_data.write_at(&mut any_bytes, 0).unwrap();
    assert_eq!(&any_bytes[..], &[0x00, 0x00, 0x0A, 0x00]);
    let mut r = PacketReader::new(&any_bytes);
    assert_eq!(
        ComponentPredicate::read_at(&mut r, 0).unwrap(),
        any_custom_data
    );
    assert!(r.is_empty());

    let any_max = ComponentPredicate::AnyValue(121);
    let mut any_max_bytes = BytesMut::new();
    any_max.write_at(&mut any_max_bytes, 0).unwrap();
    assert_eq!(&any_max_bytes[..], &[0x00, 121, 0x0A, 0x00]);
    let mut r = PacketReader::new(&any_max_bytes);
    assert_eq!(ComponentPredicate::read_at(&mut r, 0).unwrap(), any_max);
    assert!(r.is_empty());

    // Concrete(0=damage) and AnyValue(0=custom_data) share numeric id 0 but
    // have distinct (is_any_value, id) dedup keys and must NOT collide.
    let matchers = DataComponentMatchers {
        exact: DataComponentExactPredicate::default(),
        partial: vec![concrete.clone(), any_custom_data.clone(), any_max.clone()],
    };
    let mut mb = BytesMut::new();
    matchers.write_at(&mut mb, 0).unwrap();
    assert_eq!(
        &mb[..],
        &[
            0x00, // exact count = 0
            0x03, // partial count = 3
            0x01, 0x00, 0x0A, 0x00, // Concrete(0=damage) + {}
            0x00, 0x00, 0x0A, 0x00, // AnyValue(0=custom_data) + {}
            0x00, 121, 0x0A, 0x00, // AnyValue(121=cushion/color) + {}
        ]
    );
    let mut mr = PacketReader::new(&mb);
    assert_eq!(
        DataComponentMatchers::read_at(&mut mr, 0).unwrap(),
        matchers
    );
    assert!(mr.is_empty());

    // Persistent DFU ItemPredicate must accept all 122 data_component_type names
    // mapped to {} (non-predicate names decode as AnyValue; predicate names that
    // also accept {} decode as Concrete when keys overlap in MC's Codec.either).
    for (cid, &name) in DATA_COMPONENT_TYPE_NAMES.iter().enumerate() {
        if PREDICATE_NAMES.contains(&name) {
            continue;
        }
        let pred = ItemPredicate {
            items: None,
            count: IntBounds::default(),
            components: Vec::new(),
            predicates: vec![ComponentPredicate::AnyValue(cid as i32)],
        };
        let dfu = pred.to_predicate(0).unwrap();
        let round = ItemPredicate::from_predicate(dfu, 0).unwrap();
        assert_eq!(round, pred, "persistent AnyValue for {name} (id {cid})");
    }
    // Duplicate (is_any_value, id) still fails closed on both branches.
    let dup_concrete = DataComponentMatchers {
        exact: DataComponentExactPredicate::default(),
        partial: vec![concrete.clone(), concrete],
    };
    assert!(dup_concrete.write_at(&mut BytesMut::new(), 0).is_err());
    let dup_any = DataComponentMatchers {
        exact: DataComponentExactPredicate::default(),
        partial: vec![any_custom_data.clone(), any_custom_data],
    };
    assert!(dup_any.write_at(&mut BytesMut::new(), 0).is_err());
}

#[test]
fn component_predicate_rejects_out_of_range_ids_on_both_either_branches() {
    // Concrete branch (0x01): valid is 0..=14; 15 and -1 must fail closed.
    for bad_concrete in [
        &[0x01u8, 15, 0x0A, 0x00][..],
        &[0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0x0F, 0x0A, 0x00][..],
    ] {
        let mut r = PacketReader::new(bad_concrete);
        assert!(ComponentPredicate::read_at(&mut r, 0).is_err());
    }
    // AnyValue branch (0x00): valid is 0..=121; 122 and -1 must fail closed.
    for bad_any in [
        &[0x00u8, 122, 0x0A, 0x00][..],
        &[0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0x0F, 0x0A, 0x00][..],
    ] {
        let mut r = PacketReader::new(bad_any);
        assert!(ComponentPredicate::read_at(&mut r, 0).is_err());
    }
    // Non-empty compound payload on AnyValue branch must fail closed.
    let non_empty_any = [0x00u8, 0x00, 0x0A, 0x01, 0x00, 0x01, b'a', 0x01, 0x00];
    assert!(ComponentPredicate::read_at(&mut PacketReader::new(&non_empty_any), 0).is_err());
    // Out-of-range AnyValue on encode must also fail closed.
    assert!(
        ComponentPredicate::AnyValue(-1)
            .write_at(&mut BytesMut::new(), 0)
            .is_err()
    );
    assert!(
        ComponentPredicate::AnyValue(122)
            .write_at(&mut BytesMut::new(), 0)
            .is_err()
    );
}

#[test]
fn typed_data_component_ids_reject_unknown_and_negative() {
    let mut valid = BytesMut::new();
    write_varint(component_ids::UNBREAKABLE, &mut valid);
    assert_eq!(
        DataComponent::decode_typed_exact(&valid).unwrap(),
        DataComponent::Unbreakable
    );

    for unsupported in [-1, 122, i32::MAX] {
        let mut body = BytesMut::new();
        write_varint(unsupported, &mut body);
        assert!(matches!(
            DataComponent::decode_typed_exact(&body),
            Err(ProtocolError::InvalidDiscriminant { value, .. }) if value == unsupported
        ));
        assert!(matches!(
            DataComponent::read_payload(unsupported, &mut PacketReader::new(&[])),
            Err(ProtocolError::InvalidDiscriminant { value, .. }) if value == unsupported
        ));
    }
}

#[test]
fn item_stack_template_recursion_respects_depth_boundary() {
    // Each parent is a real ItemStackTemplate with one USE_REMAINDER
    // component; the terminal stack has an empty patch. At most 33 parents.
    fn nested_wire(parents: usize) -> BytesMut {
        let mut wire = BytesMut::new();
        for _ in 0..parents {
            for value in [1, 1, 1, 0, component_ids::USE_REMAINDER] {
                write_varint(value, &mut wire);
            }
        }
        for value in [1, 1, 0, 0] {
            write_varint(value, &mut wire);
        }
        wire
    }

    let at_limit = nested_wire(32);
    let mut reader = PacketReader::new(&at_limit);
    let decoded = ItemStackTemplate::read(&mut reader).unwrap();
    assert!(reader.is_empty());
    let mut child = &decoded;
    for _ in 0..32 {
        assert_eq!((child.item_id, child.count), (1, 1));
        assert!(child.patch.removed.is_empty());
        match child.patch.added.as_slice() {
            [DataComponent::UseRemainder(next)] => child = next,
            other => panic!("expected one nested remainder, got {other:?}"),
        }
    }
    assert!(child.patch.added.is_empty() && child.patch.removed.is_empty());
    let mut reencoded = BytesMut::new();
    decoded.write(&mut reencoded).unwrap();
    assert_eq!(reencoded, at_limit);

    let beyond_limit = nested_wire(33);
    assert!(matches!(
        ItemStackTemplate::read(&mut PacketReader::new(&beyond_limit)),
        Err(ProtocolError::LengthExceedsLimit { len: 33, max: 32 })
    ));
    let too_deep = ItemStackTemplate {
        item_id: 1,
        count: 1,
        patch: DataComponentPatch {
            added: vec![DataComponent::UseRemainder(Box::new(decoded))],
            removed: vec![],
        },
    };
    assert!(matches!(
        too_deep.write(&mut BytesMut::new()),
        Err(ProtocolError::LengthExceedsLimit { len: 33, max: 32 })
    ));
}

#[test]
fn typed_damage_rejects_negative_varint_on_both_wire_directions() {
    for damage in [0, 42] {
        let mut body = BytesMut::new();
        write_varint(component_ids::DAMAGE, &mut body);
        write_varint(damage, &mut body);
        assert_eq!(
            DataComponent::decode_typed_exact(&body).unwrap(),
            DataComponent::Damage(damage)
        );
    }
    let mut negative = BytesMut::new();
    write_varint(component_ids::DAMAGE, &mut negative);
    write_varint(-1, &mut negative);
    assert!(matches!(
        DataComponent::decode_typed_exact(&negative),
        Err(ProtocolError::InvalidDiscriminant { value: -1, .. })
    ));
    assert!(matches!(
        DataComponent::Damage(-1).write_typed(&mut BytesMut::new()),
        Err(ProtocolError::InvalidDiscriminant { value: -1, .. })
    ));
}

#[test]
fn item_text_components_reject_nontext_nbt_roots() {
    // A structurally valid anonymous TAG_Int is not a text component.
    let nontext = nbt(&[3, 0, 0, 0, 7]);
    assert_eq!(nontext.root_type(), 3);
    let valid = text();
    for (id, prefix, expected) in [
        (
            component_ids::CUSTOM_NAME,
            &[][..],
            DataComponent::CustomName(valid.clone()),
        ),
        (
            component_ids::LORE,
            &[1][..],
            DataComponent::Lore(vec![valid.clone()]),
        ),
    ] {
        let mut body = BytesMut::new();
        write_varint(id, &mut body);
        body.extend_from_slice(prefix);
        body.extend_from_slice(valid.as_bytes());
        assert_eq!(DataComponent::decode_typed_exact(&body).unwrap(), expected);

        let mut bad = BytesMut::new();
        write_varint(id, &mut bad);
        bad.extend_from_slice(prefix);
        bad.extend_from_slice(nontext.as_bytes());
        assert!(matches!(
            DataComponent::decode_typed_exact(&bad),
            Err(ProtocolError::InvalidDiscriminant { value: 3, .. })
        ));
    }
    for bad in [
        DataComponent::CustomName(nontext.clone()),
        DataComponent::Lore(vec![nontext]),
    ] {
        assert!(matches!(
            bad.write_typed(&mut BytesMut::new()),
            Err(ProtocolError::InvalidDiscriminant { value: 3, .. })
        ));
    }
}

#[test]
fn container_component_enforces_256_slot_wire_limit() {
    // A complete, bounded payload with each slot encoded as absent.
    fn empty_container_wire(count: usize) -> BytesMut {
        let mut wire = BytesMut::new();
        write_varint(component_ids::CONTAINER, &mut wire);
        write_varint(count as i32, &mut wire);
        for _ in 0..count {
            wire.put_u8(0);
        }
        wire
    }

    let valid = DataComponent::Container(vec![None; 256]);
    let wire = empty_container_wire(256);
    assert_eq!(DataComponent::decode_typed_exact(&wire).unwrap(), valid);
    let mut encoded = BytesMut::new();
    valid.write_typed(&mut encoded).unwrap();
    assert_eq!(encoded, wire);

    assert!(matches!(
        DataComponent::decode_typed_exact(&empty_container_wire(257)),
        Err(ProtocolError::LengthExceedsLimit { len: 257, max: 256 })
    ));
    assert!(matches!(
        DataComponent::Container(vec![None; 257]).write_typed(&mut BytesMut::new()),
        Err(ProtocolError::LengthExceedsLimit { len: 257, max: 256 })
    ));
}

#[test]
fn s11k_inventory_packet_codecs_263_exact_layout() {
    assert_eq!(
        [
            Attack::PACKET_ID,
            ContainerClickC2S::PACKET_ID,
            ContainerCloseC2S::PACKET_ID,
            Interact::PACKET_ID,
            SetCarriedItemC2S::PACKET_ID,
            UseItem::PACKET_ID
        ],
        [1, 18, 19, 26, 54, 67]
    );
    assert_eq!(
        crate::generated::registries::item::by_id(1),
        Some("minecraft:stone")
    );
    assert_eq!(data_component_type::by_id(0), Some("minecraft:custom_data"));
    assert_eq!(data_component_type::by_id(6), Some("minecraft:custom_name"));
    let hashed = HashedStack::Present {
        item_id: 1,
        count: 2,
        added_hashes: vec![(0, -2)],
        removed: vec![6],
    };
    let click = ContainerClickC2S {
        container_id: 300,
        state_id: 129,
        slot: -999,
        button: -1,
        click_type: ClickType::QuickCraft,
        changed_slots: vec![ChangedSlot {
            slot: 2,
            stack: hashed,
        }],
        carried_item: HashedStack::Empty,
    };
    let expected = [
        0xac, 2, 0x81, 1, 0xfc, 0x19, 0xff, 5, 1, 0, 2, 1, 1, 2, 1, 0, 0xff, 0xff, 0xff, 0xfe, 1,
        6, 0,
    ];
    let mut wire = BytesMut::new();
    click.encode_body(&mut wire).unwrap();
    assert_eq!(wire.as_ref(), &expected);
    assert_eq!(
        ContainerClickC2S::decode(&mut PacketReader::new(&expected)).unwrap(),
        click
    );
    for cut in 0..expected.len() {
        assert!(ContainerClickC2S::decode(&mut PacketReader::new(&expected[..cut])).is_err());
    }
    let interact = Interact {
        entity_id: 300,
        hand: InteractionHand::MainHand,
        location: DVec3::new(1.0, 0.0, 0.0),
        using_secondary_action: true,
    };
    wire.clear();
    interact.encode_body(&mut wire).unwrap();
    // LpVec3 Java pack: scale=1, qx=32766, qy=qz=16383, low 2
    // bytes followed by big-endian high 4 bytes.
    let expected = [0xac, 2, 0, 0xf1, 0xff, 0x7f, 0xfe, 0xff, 0xff, 1];
    assert_eq!(wire.as_ref(), &expected);
    assert_eq!(
        Interact::decode(&mut PacketReader::new(&expected)).unwrap(),
        interact
    );
    let use_item = UseItem {
        hand: InteractionHand::OffHand,
        sequence: 300,
        yaw: 1.5,
        pitch: -2.5,
    };
    wire.clear();
    use_item.encode_body(&mut wire).unwrap();
    assert_eq!(
        wire.as_ref(),
        &[1, 0xac, 2, 0x3f, 0xc0, 0, 0, 0xc0, 0x20, 0, 0]
    );
    assert_eq!(
        UseItem::decode(&mut PacketReader::new(&wire)).unwrap(),
        use_item
    );
    assert!(
        HashedStack::decode_exact(&[1, 0xfa, 0x0c, 1, 0, 0]).is_err(),
        "out-of-registry item 1658"
    );
    assert!(
        HashedStack::decode_exact(&[1, 1, 2, 1, 122, 0, 0, 0, 0, 0]).is_err(),
        "out-of-registry component 122"
    );
}
