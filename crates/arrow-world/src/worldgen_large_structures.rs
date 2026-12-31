#![forbid(unsafe_code)]

//! Source-derived large structure starts and selected code-piece/template placement.
//! Structure topology, partial geometry projection, and ordered native placement
//! receipts are distinct; incomplete raster programs do not produce success.
use std::collections::{BTreeMap,BTreeSet};
use crate::block_props::{
    BlockMirror,BlockRotation,BlockStateTransforms,SturdyFace263,SturdySupport263,block_meta,
    official_26_3,official_block_physics_26_3,
};
use crate::worldgen::{AssetError,AssetResult,LegacyWorldgenRandom,WorldgenAssets,WorldgenRandom};
use crate::worldgen_p1::{P1Box,TemplateTransform};
use arrow_protocol::{generated::{blocks,registries::entity_type},nbt::{NbtCompound,NbtTag}};

fn fail(s:impl Into<String>)->AssetError{AssetError::Invalid(s.into())}
fn require(ok:bool,msg:&str)->AssetResult<()>{if ok{Ok(())}else{Err(fail(msg))}}
fn add(a:i32,b:i32)->AssetResult<i32>{a.checked_add(b).ok_or_else(||fail("large structure coordinate overflow"))}
fn offset(a:[i32;3],b:[i32;3])->AssetResult<[i32;3]>{Ok([add(a[0],b[0])?,add(a[1],b[1])?,add(a[2],b[2])?])}
fn default_state(t:&BlockStateTransforms,name:&str)->AssetResult<u32>{
    let id=blocks::default_state_id(name).and_then(|v|u32::try_from(v).ok()).ok_or_else(||fail(format!("unknown block {name}")))?;
    require(t.describe(id).is_some_and(|v|v.name==name),"large piece default registry mismatch")?;Ok(id)
}
fn state(t:&BlockStateTransforms,name:&str,props:&[(&str,&str)])->AssetResult<u32>{
    let mut key=t.describe(default_state(t,name)?).ok_or_else(||fail("unknown default state"))?.clone();
    for &(k,v) in props{let property=key.properties.get_mut(k).ok_or_else(||fail(format!("unknown {name} property {k}")))?;*property=v.to_owned();}
    t.resolve_exact(&key).ok_or_else(||fail(format!("missing exact {name} state {:?}",key.properties)))
}
fn state_name(t:&BlockStateTransforms,id:u32)->AssetResult<&str>{t.describe(id).map(|b|b.name.as_str()).ok_or_else(||fail("unknown large structure block state"))}
#[derive(Debug,Clone,Copy,PartialEq,Eq,PartialOrd,Ord)]
pub enum LargeDirection{North,East,South,West}
impl LargeDirection{
    fn state_transform(self)->(BlockMirror,BlockRotation){match self{
        Self::North=>(BlockMirror::None,BlockRotation::None),Self::South=>(BlockMirror::LeftRight,BlockRotation::None),
        Self::East=>(BlockMirror::None,BlockRotation::Clockwise90),Self::West=>(BlockMirror::LeftRight,BlockRotation::Clockwise90),
    }}
    fn coordinate_transform(self,b:P1Box)->TemplateTransform{
        let lo=P1Box::min(&b);let hi=b.max_inclusive();
        let (origin,mirror,rotation)=match self{
            Self::North=>([lo[0],lo[1],hi[2]],BlockMirror::LeftRight,BlockRotation::None),
            Self::South=>(lo,BlockMirror::None,BlockRotation::None),
            Self::East=>(lo,BlockMirror::LeftRight,BlockRotation::Clockwise90),
            Self::West=>([hi[0],lo[1],lo[2]],BlockMirror::None,BlockRotation::Clockwise90),
        };
        TemplateTransform{origin,pivot:[0;3],mirror,rotation}
    }
    fn oriented_bounds(self,anchor:[i32;3],off:[i32;3],size:[i32;3])->AssetResult<P1Box>{
        // Actual inclusive BoundingBox.orientBox cases, represented using
        // the shared P1Box half-open primitive.
        let[x,y,z]=anchor;let[ox,oy,oz]=off;let[w,h,d]=size;
        let y0=add(y,oy)?;let y1=add(y0,h-1)?;
        let (x0,z0,x1,z1)=match self{
            Self::North=>(add(x,ox)?,add(add(z,-d+1)?,oz)?,add(add(x,ox)?,w-1)?,add(z,oz)?),
            Self::South=>(add(x,ox)?,add(z,oz)?,add(add(x,ox)?,w-1)?,add(add(z,oz)?,d-1)?),
            Self::West=>(add(add(x,-d+1)?,oz)?,add(z,ox)?,add(x,oz)?,add(add(z,ox)?,w-1)?),
            Self::East=>(add(x,oz)?,add(z,ox)?,add(add(x,oz)?,d-1)?,add(add(z,ox)?,w-1)?),
        };
        P1Box::from_inclusive([x0,y0,z0],[x1,y1,z1])
    }
}
#[derive(Debug,Clone,Copy,PartialEq,Eq,PartialOrd,Ord)]
pub enum FortressPiece{
    Start,BridgeCrossing,BridgeStraight,BridgeEndFiller,CastleEntrance,CastleSmallCorridor,
    CastleSmallCorridorLeftTurn,CastleSmallCorridorRightTurn,CastleStalkRoom,MonsterThrone,StairsRoom,
    CastleCorridorTBalcony,CastleCorridorStairs,CastleSmallCorridorCrossing,RoomCrossing,
}
impl FortressPiece{
    pub fn name(self)->&'static str{match self{
        Self::Start=>"StartPiece",Self::BridgeCrossing=>"BridgeCrossing",Self::BridgeStraight=>"BridgeStraight",
        Self::BridgeEndFiller=>"BridgeEndFiller",Self::CastleEntrance=>"CastleEntrance",Self::CastleSmallCorridor=>"CastleSmallCorridorPiece",
        Self::CastleSmallCorridorLeftTurn=>"CastleSmallCorridorLeftTurnPiece",Self::CastleSmallCorridorRightTurn=>"CastleSmallCorridorRightTurnPiece",
        Self::CastleStalkRoom=>"CastleStalkRoom",Self::MonsterThrone=>"MonsterThrone",Self::StairsRoom=>"StairsRoom",
        Self::CastleCorridorTBalcony=>"CastleCorridorTBalconyPiece",Self::CastleCorridorStairs=>"CastleCorridorStairsPiece",
        Self::CastleSmallCorridorCrossing=>"CastleSmallCorridorCrossingPiece",Self::RoomCrossing=>"RoomCrossing",
    }}
    fn spec(self)->([i32;3],[i32;3]){match self{
        Self::Start=>([0,0,0],[19,10,19]),
        Self::BridgeCrossing=>([-8,-3,0],[19,10,19]),Self::BridgeStraight=>([-1,-3,0],[5,10,19]),
        Self::BridgeEndFiller=>([-1,-3,0],[5,10,8]),Self::CastleEntrance|Self::CastleStalkRoom=>([-5,-3,0],[13,14,13]),
        Self::CastleSmallCorridor|Self::CastleSmallCorridorLeftTurn|Self::CastleSmallCorridorRightTurn|Self::CastleSmallCorridorCrossing=>([-1,0,0],[5,7,5]),
        Self::MonsterThrone=>([-2,0,0],[7,8,9]),Self::StairsRoom=>([-2,0,0],[7,11,7]),
        Self::CastleCorridorTBalcony=>([-3,0,0],[9,7,9]),Self::CastleCorridorStairs=>([-1,-7,0],[5,14,10]),
        Self::RoomCrossing=>([-2,0,0],[7,9,7]),
    }}
    pub fn candidate_bounds(self,anchor:[i32;3],direction:LargeDirection,existing:&[P1Box])->AssetResult<Option<P1Box>>{
        if self==Self::Start{return Err(fail("start uses selected root bounding box"));}
        let(off,size)=self.spec();let b=direction.oriented_bounds(anchor,off,size)?;
        Ok((P1Box::min(&b)[1]>10&&!existing.iter().any(|candidate|candidate.intersection(b).is_some())).then_some(b))
    }
}
#[derive(Debug,Clone,Copy)]
pub struct FortressWeight{pub piece:FortressPiece,pub weight:u32,pub max_count:Option<u32>,pub repeat:bool}
pub const FORTRESS_BRIDGE_WEIGHTS:[FortressWeight;6]=[
    FortressWeight{piece:FortressPiece::BridgeStraight,weight:30,max_count:None,repeat:true},
    FortressWeight{piece:FortressPiece::BridgeCrossing,weight:10,max_count:Some(4),repeat:false},
    FortressWeight{piece:FortressPiece::RoomCrossing,weight:10,max_count:Some(4),repeat:false},
    FortressWeight{piece:FortressPiece::StairsRoom,weight:10,max_count:Some(3),repeat:false},
    FortressWeight{piece:FortressPiece::MonsterThrone,weight:5,max_count:Some(2),repeat:false},
    FortressWeight{piece:FortressPiece::CastleEntrance,weight:5,max_count:Some(1),repeat:false},
];
pub const FORTRESS_CASTLE_WEIGHTS:[FortressWeight;7]=[
    FortressWeight{piece:FortressPiece::CastleSmallCorridor,weight:25,max_count:None,repeat:true},
    FortressWeight{piece:FortressPiece::CastleSmallCorridorCrossing,weight:15,max_count:Some(5),repeat:false},
    FortressWeight{piece:FortressPiece::CastleSmallCorridorRightTurn,weight:5,max_count:Some(10),repeat:false},
    FortressWeight{piece:FortressPiece::CastleSmallCorridorLeftTurn,weight:5,max_count:Some(10),repeat:false},
    FortressWeight{piece:FortressPiece::CastleCorridorStairs,weight:10,max_count:Some(3),repeat:true},
    FortressWeight{piece:FortressPiece::CastleCorridorTBalcony,weight:7,max_count:Some(2),repeat:false},
    FortressWeight{piece:FortressPiece::CastleStalkRoom,weight:5,max_count:Some(2),repeat:false},
];

// MC 26.3 NetherFortressStructure.generatePieces, StartPiece and
// NetherBridgePiece.generatePiece/generateAndAddPiece. Placement selection
// deliberately starts from an already eligible structure chunk. Placement-set
// selection and biome admission precede this generator in the native owner.
#[derive(Clone,Copy)]
enum ChildSide { Forward, Left, Right }
fn root_chunk_origin(chunk_x:i32,chunk_z:i32)->AssetResult<[i32;2]>{
    Ok([chunk_x.checked_mul(16).ok_or_else(||fail("structure chunk x overflow"))?,
        chunk_z.checked_mul(16).ok_or_else(||fail("structure chunk z overflow"))?])
}
fn horizontal_direction(random:&mut LegacyWorldgenRandom)->AssetResult<LargeDirection>{
    // Direction.Plane.HORIZONTAL declaration order.
    Ok([LargeDirection::North,LargeDirection::East,LargeDirection::South,LargeDirection::West][random.next_bounded(4)? as usize])
}
fn child_anchor(bounds:P1Box,orientation:LargeDirection,side:ChildSide,a:i32,b:i32)->AssetResult<([i32;3],LargeDirection)>{
    use LargeDirection as D;
    let lo=P1Box::min(&bounds);let hi=bounds.max_exclusive();
    match side{
        ChildSide::Forward=>match orientation{
            D::North=>Ok(([add(lo[0],a)?,add(lo[1],b)?,add(lo[2],-1)?],D::North)),
            D::South=>Ok(([add(lo[0],a)?,add(lo[1],b)?,hi[2]],D::South)),
            D::West=>Ok(([add(lo[0],-1)?,add(lo[1],b)?,add(lo[2],a)?],D::West)),
            D::East=>Ok(([hi[0],add(lo[1],b)?,add(lo[2],a)?],D::East)),
        },
        ChildSide::Left=>match orientation{
            D::North|D::South=>Ok(([add(lo[0],-1)?,add(lo[1],a)?,add(lo[2],b)?],D::West)),
            D::West|D::East=>Ok(([add(lo[0],b)?,add(lo[1],a)?,add(lo[2],-1)?],D::North)),
        },
        ChildSide::Right=>match orientation{
            D::North|D::South=>Ok(([hi[0],add(lo[1],a)?,add(lo[2],b)?],D::East)),
            D::West|D::East=>Ok(([add(lo[0],b)?,add(lo[1],a)?,hi[2]],D::South)),
        },
    }
}
fn move_piece_y(piece:&mut PlannedLargePiece,dy:i32)->AssetResult<()>{
    piece.bounds=P1Box::half_open(offset(P1Box::min(&piece.bounds),[0,dy,0])?,offset(piece.bounds.max_exclusive(),[0,dy,0])?)?;
    Ok(())
}
struct FortressBuilder{
    random:LegacyWorldgenRandom,
    pieces:Vec<PlannedLargePiece>,
    bounds:Vec<P1Box>,
    pending:Vec<usize>,
    bridge:Vec<(FortressWeight,u32)>,
    castle:Vec<(FortressWeight,u32)>,
    previous:Option<FortressPiece>,
}
impl FortressBuilder{
    fn create(random:&mut LegacyWorldgenRandom,bounds:&[P1Box],kind:FortressPiece,
        anchor:[i32;3],dir:LargeDirection,depth:u32)->AssetResult<Option<PlannedLargePiece>>{
        let Some(b)=kind.candidate_bounds(anchor,dir,bounds)? else{return Ok(None);};
        let state=match kind{
            FortressPiece::BridgeEndFiller=>FortressPieceState::EndFiller{self_seed:random.next_int()},
            FortressPiece::CastleSmallCorridorLeftTurn|FortressPiece::CastleSmallCorridorRightTurn=>
                FortressPieceState::Chest{needed:random.next_bounded(3)?==0},
            FortressPiece::MonsterThrone=>FortressPieceState::Spawner{placed:false},
            FortressPiece::Start|FortressPiece::BridgeCrossing|FortressPiece::BridgeStraight|FortressPiece::CastleEntrance|
            FortressPiece::CastleSmallCorridor|FortressPiece::CastleStalkRoom|FortressPiece::StairsRoom|
            FortressPiece::CastleCorridorTBalcony|FortressPiece::CastleCorridorStairs|
            FortressPiece::CastleSmallCorridorCrossing|FortressPiece::RoomCrossing=>FortressPieceState::Plain,
        };
        Ok(Some(PlannedLargePiece::fortress(kind,b,depth,dir,state)?))
    }
    fn push(&mut self,p:PlannedLargePiece)->AssetResult<()>{
        require(self.pieces.len()<65_536,"fortress generation exceeds bounded piece inventory")?;
        self.pending.push(self.pieces.len());self.bounds.push(p.bounds);self.pieces.push(p);Ok(())
    }
    fn child(&mut self,parent:&PlannedLargePiece,side:ChildSide,a:i32,b:i32,castle:bool)->AssetResult<()>{
        let orientation=parent.orientation.ok_or_else(||fail("fortress piece missing direction"))?;
        let(anchor,dir)=child_anchor(parent.bounds,orientation,side,a,b)?;
        let root=P1Box::min(&self.bounds[0]);
        if (i64::from(anchor[0])-i64::from(root[0])).abs()>112||(i64::from(anchor[2])-i64::from(root[2])).abs()>112{
            // Native generateAndAddPiece returns this candidate without
            // adding it to the builder. A valid candidate still consumes its
            // saved selfSeed at the parent's depth.
            drop(Self::create(&mut self.random,&self.bounds,FortressPiece::BridgeEndFiller,anchor,dir,parent.depth)?);
            return Ok(());
        }
        let depth=parent.depth+1;
        let entries=if castle{&mut self.castle}else{&mut self.bridge};
        // updatePieceWeight is -1 once all limited entries are exhausted,
        // even when an unlimited straight corridor remains in the list.
        let can_place=entries.iter().any(|(w,n)|w.max_count.is_some_and(|max|*n<max));
        if can_place&&depth<=30{
            let total=entries.iter().map(|(w,_)|w.weight).sum::<u32>();
            for _ in 0..5{
                let mut selected=self.random.next_bounded(total)? as i32;
                for i in 0..entries.len(){
                    let(w,count)=entries[i];
                    selected-=w.weight as i32;
                    if selected>=0{continue;}
                    if w.max_count.is_some_and(|max|count>=max)||(self.previous==Some(w.piece)&&!w.repeat){break;}
                    // Failed collision leaves the residual negative so
                    // the next weight is attempted, as in native iterator.
                    if let Some(p)=Self::create(&mut self.random,&self.bounds,w.piece,anchor,dir,depth)?{
                        self.previous=Some(w.piece);
                        entries[i].1+=1;
                        if w.max_count==Some(entries[i].1){entries.remove(i);}
                        return self.push(p);
                    }
                }
            }
        }
        if let Some(p)=Self::create(&mut self.random,&self.bounds,FortressPiece::BridgeEndFiller,anchor,dir,depth)?{self.push(p)?;}
        Ok(())
    }
    fn expand(&mut self,index:usize)->AssetResult<()>{
        use ChildSide::{Forward,Left,Right};
        use FortressPiece as F;
        let p=self.pieces[index].clone();
        let PieceProgram::Fortress(kind,_)=p.program else{return Err(fail("non-fortress piece in builder"));};
        match kind{
            F::Start|F::BridgeCrossing=>{
                self.child(&p,Forward,8,3,false)?;self.child(&p,Left,3,8,false)?;self.child(&p,Right,3,8,false)?;
            },
            F::BridgeStraight=>self.child(&p,Forward,1,3,false)?,
            F::RoomCrossing=>{
                self.child(&p,Forward,2,0,false)?;self.child(&p,Left,0,2,false)?;self.child(&p,Right,0,2,false)?;
            },
            F::StairsRoom=>self.child(&p,Right,6,2,false)?,
            F::CastleEntrance=>self.child(&p,Forward,5,3,true)?,
            F::CastleSmallCorridor|F::CastleCorridorStairs=>self.child(&p,Forward,1,0,true)?,
            F::CastleSmallCorridorCrossing=>{
                self.child(&p,Forward,1,0,true)?;self.child(&p,Left,0,1,true)?;self.child(&p,Right,0,1,true)?;
            },
            F::CastleSmallCorridorLeftTurn=>self.child(&p,Left,0,1,true)?,
            F::CastleSmallCorridorRightTurn=>self.child(&p,Right,0,1,true)?,
            F::CastleStalkRoom=>{self.child(&p,Forward,5,3,true)?;self.child(&p,Forward,5,11,true)?;},
            F::CastleCorridorTBalcony=>{
                let side=if matches!(p.orientation,Some(LargeDirection::West|LargeDirection::North)){5}else{1};
                let castle=self.random.next_bounded(8)?>0;self.child(&p,Left,0,side,castle)?;
                let castle=self.random.next_bounded(8)?>0;self.child(&p,Right,0,side,castle)?;
            },
            F::BridgeEndFiller|F::MonsterThrone=>{},
        }
        Ok(())
    }
}
/// Derive the complete selected-chunk fortress start and its ordered pieces
/// using the native legacy seed and pending-child queue. This is a plan,
/// not a receipt that a native world has applied the projected blocks.
pub fn generate_nether_fortress(assets:&WorldgenAssets,world_seed:i64,chunk_x:i32,chunk_z:i32)->AssetResult<LargeStructurePlacementPlan>{
    let[x,z]=root_chunk_origin(chunk_x,chunk_z)?;
    let mut random=WorldgenRandom::legacy(0);random.set_large_feature_seed(world_seed,chunk_x,chunk_z);
    let dir=horizontal_direction(&mut random)?;
    let lo=[add(x,2)?,64,add(z,2)?];
    let root=P1Box::half_open(lo,offset(lo,[19,10,19])?)?;
    let start=PlannedLargePiece::fortress(FortressPiece::Start,root,0,dir,FortressPieceState::Plain)?;
    let mut builder=FortressBuilder{random,pieces:vec![start],bounds:vec![root],pending:Vec::new(),
        bridge:FORTRESS_BRIDGE_WEIGHTS.into_iter().map(|w|(w,0)).collect(),
        castle:FORTRESS_CASTLE_WEIGHTS.into_iter().map(|w|(w,0)).collect(),previous:None};
    builder.expand(0)?;
    while !builder.pending.is_empty(){
        let selected=builder.random.next_bounded(builder.pending.len() as u32)? as usize;
        let i=builder.pending.remove(selected);builder.expand(i)?;
    }
    // StructurePiecesBuilder.moveInsideHeights(48,70) uses an exclusive
    // bound for spare height, and consumes no draw when spare <= 1.
    let lo=builder.bounds.iter().map(|b|P1Box::min(b)[1]).min().ok_or_else(||fail("empty fortress bounds"))?;
    let hi=builder.bounds.iter().map(|b|b.max_exclusive()[1]).max().ok_or_else(||fail("empty fortress bounds"))?;
    let spare=23-(hi-lo);
    let target=if spare>1{48+builder.random.next_bounded(spare as u32)? as i32}else{48};
    for p in &mut builder.pieces{move_piece_y(p,target-lo)?;}
    LargeStructurePlacementPlan::from_selected_pieces(assets,"minecraft:fortress",builder.pieces)
}

/// Stronghold start graph and native constructor fields. This inventory is
/// separate from a complete rasterizable placement plan. The selected
/// piece API admits only the implemented exact programs.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum StrongholdDoor { Opening, Wood, Grates, Iron }
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum StrongholdPieceKind {
    Start, Straight, PrisonHall, LeftTurn, RightTurn, RoomCrossing, StraightStairsDown,
    StairsDown, FiveCrossing, ChestCorridor, Library, PortalRoom, FillerCorridor,
}
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum StrongholdPieceFields {
    Plain, Straight{left:bool,right:bool}, RoomCrossing{variant:u8},
    FiveCrossing{left_low:bool,left_high:bool,right_low:bool,right_high:bool},
    Library{tall:bool}, Filler{steps:u8}, ChestCorridor{placed:bool}, PortalRoom{spawner_placed:bool},
}
#[derive(Debug,Clone,Copy)]
pub struct StrongholdTopologyPiece {
    pub kind:StrongholdPieceKind,pub bounds:P1Box,pub depth:u32,pub orientation:LargeDirection,
    pub door:StrongholdDoor,pub fields:StrongholdPieceFields,
}
#[derive(Debug)]
pub struct StrongholdTopology {
    pub pieces:Vec<StrongholdTopologyPiece>,pub portal_index:usize,pub attempts:u32,
}
impl StrongholdTopology {
    /// Convert an implemented topology piece to a native-ready selected
    /// piece projector; other programs cannot be represented as success.
    pub fn selected_piece(&self,i:usize)->AssetResult<PlannedLargePiece>{
        use StrongholdPieceKind as K;
        let p=*self.pieces.get(i).ok_or_else(||fail("stronghold piece index out of bounds"))?;
        let(name,size,chest_placed)=match (p.kind,p.fields){
            (K::Start,StrongholdPieceFields::Plain)=>("StartPiece",[5,11,5],false),
            (K::Straight,StrongholdPieceFields::Straight{..})=>("Straight",[5,5,7],false),
            (K::PrisonHall,StrongholdPieceFields::Plain)=>("PrisonHall",[9,5,11],false),
            (K::LeftTurn,StrongholdPieceFields::Plain)=>("LeftTurn",[5,5,5],false),
            (K::RightTurn,StrongholdPieceFields::Plain)=>("RightTurn",[5,5,5],false),
            (K::StraightStairsDown,StrongholdPieceFields::Plain)=>("StraightStairsDown",[5,11,8],false),
            (K::StairsDown,StrongholdPieceFields::Plain)=>("StairsDown",[5,11,5],false),
            (K::ChestCorridor,StrongholdPieceFields::ChestCorridor{placed})=>("ChestCorridor",[5,5,7],placed),
            (K::FillerCorridor,StrongholdPieceFields::Filler{steps})=>{
                require((2..=3).contains(&steps),"native stronghold filler steps outside bound")?;
                ("FillerCorridor",[5,5,i32::from(steps)],false)
            }
            (K::PortalRoom,StrongholdPieceFields::PortalRoom{spawner_placed})=>
                return PlannedLargePiece::portal_room(p.bounds,p.depth,p.orientation,spawner_placed),
            (K::RoomCrossing,StrongholdPieceFields::RoomCrossing{variant})=>{
                require(variant<=4,"native room crossing design out of range")?;("RoomCrossing",[11,7,11],false)
            }
            (K::FiveCrossing,StrongholdPieceFields::FiveCrossing{..})=>("FiveCrossing",[10,9,11],false),
            (K::Library,StrongholdPieceFields::Library{tall})=>("Library",[14,if tall{11}else{6},15],false),
            (kind,fields)=>return Err(fail(format!("stronghold constructor field mismatch {kind:?}/{fields:?}"))),
        };
        require(p.depth<=51,"stronghold selected depth outside native bound")?;
        verify_size(p.bounds,p.orientation,size)?;
        let(mirror,rotation)=p.orientation.state_transform();
        Ok(PlannedLargePiece{name:name.to_owned(),bounds:p.bounds,depth:p.depth,orientation:Some(p.orientation),template_name:None,
            mirror,rotation,program:PieceProgram::StrongholdSelected(p,chest_placed)})
    }
    pub fn portal_placement(&self)->AssetResult<PlannedLargePiece>{
        let p=self.pieces.get(self.portal_index).ok_or_else(||fail("stronghold portal index out of bounds"))?;
        let StrongholdPieceFields::PortalRoom{spawner_placed}=p.fields else{return Err(fail("stronghold portal index is not a portal room"));};
        PlannedLargePiece::portal_room(p.bounds,p.depth,p.orientation,spawner_placed)
    }
    /// Convert all 13 Stronghold piece kinds in this topology into a complete
    /// chunk-clippable placement plan.
    pub fn into_placement_plan(&self,assets:&WorldgenAssets)->AssetResult<LargeStructurePlacementPlan>{
        let mut pieces=Vec::with_capacity(self.pieces.len());
        for i in 0..self.pieces.len(){pieces.push(self.selected_piece(i)?);}
        LargeStructurePlacementPlan::from_selected_pieces(assets,"minecraft:stronghold",pieces)
    }
}
// Root Start and collision Filler are not weighted constructors. A
// distinct input type prevents either from entering the native weighted
// factory rather than accepting them and returning a grouped rejection.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
enum StrongholdWeightedKind{Straight,PrisonHall,LeftTurn,RightTurn,RoomCrossing,StraightStairsDown,StairsDown,FiveCrossing,ChestCorridor,Library,PortalRoom}
impl StrongholdWeightedKind{
    fn kind(self)->StrongholdPieceKind{match self{
        Self::Straight=>StrongholdPieceKind::Straight,
        Self::PrisonHall=>StrongholdPieceKind::PrisonHall,
        Self::LeftTurn=>StrongholdPieceKind::LeftTurn,
        Self::RightTurn=>StrongholdPieceKind::RightTurn,
        Self::RoomCrossing=>StrongholdPieceKind::RoomCrossing,
        Self::StraightStairsDown=>StrongholdPieceKind::StraightStairsDown,
        Self::StairsDown=>StrongholdPieceKind::StairsDown,
        Self::FiveCrossing=>StrongholdPieceKind::FiveCrossing,
        Self::ChestCorridor=>StrongholdPieceKind::ChestCorridor,
        Self::Library=>StrongholdPieceKind::Library,
        Self::PortalRoom=>StrongholdPieceKind::PortalRoom,
    }}
}
const STRONGHOLD_WEIGHTS:[(StrongholdWeightedKind,u32,u32,u32);11]=[
    (StrongholdWeightedKind::Straight,40,0,0),(StrongholdWeightedKind::PrisonHall,5,5,0),
    (StrongholdWeightedKind::LeftTurn,20,0,0),(StrongholdWeightedKind::RightTurn,20,0,0),
    (StrongholdWeightedKind::RoomCrossing,10,6,0),(StrongholdWeightedKind::StraightStairsDown,5,5,0),
    (StrongholdWeightedKind::StairsDown,5,5,0),(StrongholdWeightedKind::FiveCrossing,5,4,0),
    (StrongholdWeightedKind::ChestCorridor,5,4,0),(StrongholdWeightedKind::Library,10,2,5),
    (StrongholdWeightedKind::PortalRoom,20,1,6),
];
fn stronghold_door(random:&mut LegacyWorldgenRandom)->AssetResult<StrongholdDoor>{
    Ok([StrongholdDoor::Opening,StrongholdDoor::Opening,StrongholdDoor::Wood,StrongholdDoor::Grates,StrongholdDoor::Iron][random.next_bounded(5)? as usize])
}
struct StrongholdBuilder{
    rng:LegacyWorldgenRandom,
    pieces:Vec<StrongholdTopologyPiece>,pending:Vec<usize>,
    weights:Vec<((StrongholdWeightedKind,u32,u32,u32),u32)>,
    previous:Option<StrongholdWeightedKind>,imposed:Option<StrongholdWeightedKind>,portal:Option<usize>,
}
impl StrongholdBuilder{
    fn intersects(&self,b:P1Box)->bool{self.pieces.iter().any(|p|p.bounds.intersection(b).is_some())}
    fn create(&mut self,k:StrongholdWeightedKind,anchor:[i32;3],dir:LargeDirection,depth:u32)->AssetResult<Option<StrongholdTopologyPiece>>{
        use StrongholdWeightedKind as K;
        let(off,size)=match k{
            K::Straight|K::ChestCorridor=>([-1,-1,0],[5,5,7]),K::PrisonHall=>([-1,-1,0],[9,5,11]),
            K::LeftTurn|K::RightTurn=>([-1,-1,0],[5,5,5]),K::RoomCrossing=>([-4,-1,0],[11,7,11]),
            K::StraightStairsDown=>([-1,-7,0],[5,11,8]),K::StairsDown=>([-1,-7,0],[5,11,5]),
            K::FiveCrossing=>([-4,-3,0],[10,9,11]),K::Library=>([-4,-1,0],[14,11,15]),
            K::PortalRoom=>([-4,-1,0],[11,8,16]),
        };
        let mut bounds=dir.oriented_bounds(anchor,off,size)?;
        if P1Box::min(&bounds)[1]<=10||self.intersects(bounds){
            if k!=K::Library{return Ok(None);}
            bounds=dir.oriented_bounds(anchor,off,[14,6,15])?;
            if P1Box::min(&bounds)[1]<=10||self.intersects(bounds){return Ok(None);}
        }
        let door=if k==K::PortalRoom{StrongholdDoor::Opening}else{stronghold_door(&mut self.rng)?};
        let fields=match k{
            K::Straight=>StrongholdPieceFields::Straight{left:self.rng.next_bounded(2)?==0,right:self.rng.next_bounded(2)?==0},
            K::RoomCrossing=>StrongholdPieceFields::RoomCrossing{variant:self.rng.next_bounded(5)? as u8},
            K::FiveCrossing=>StrongholdPieceFields::FiveCrossing{left_low:self.rng.next_boolean(),left_high:self.rng.next_boolean(),
                right_low:self.rng.next_boolean(),right_high:self.rng.next_bounded(3)?>0},
            K::Library=>StrongholdPieceFields::Library{tall:bounds.max_exclusive()[1]-P1Box::min(&bounds)[1]>6},
            K::ChestCorridor=>StrongholdPieceFields::ChestCorridor{placed:false},
            K::PortalRoom=>StrongholdPieceFields::PortalRoom{spawner_placed:false},
            K::PrisonHall|K::LeftTurn|K::RightTurn|K::StraightStairsDown|K::StairsDown=>StrongholdPieceFields::Plain,
        };
        Ok(Some(StrongholdTopologyPiece{kind:k.kind(),bounds,depth,orientation:dir,door,fields}))
    }
    fn filler(&self,anchor:[i32;3],dir:LargeDirection,depth:u32)->AssetResult<Option<StrongholdTopologyPiece>>{
        let b=dir.oriented_bounds(anchor,[-1,-1,0],[5,5,4])?;
        let Some(hit)=self.pieces.iter().find(|p|p.bounds.intersection(b).is_some()) else{return Ok(None);};
        if P1Box::min(&hit.bounds)[1]!=P1Box::min(&b)[1]{return Ok(None);}
        for n in [2,1]{
            let shorter=dir.oriented_bounds(anchor,[-1,-1,0],[5,5,n])?;
            if hit.bounds.intersection(shorter).is_none(){
                let bounds=dir.oriented_bounds(anchor,[-1,-1,0],[5,5,n+1])?;
                if P1Box::min(&bounds)[1]<=1{return Ok(None);}
                return Ok(Some(StrongholdTopologyPiece{kind:StrongholdPieceKind::FillerCorridor,bounds,depth,orientation:dir,
                    door:StrongholdDoor::Opening,fields:StrongholdPieceFields::Filler{steps:(n+1) as u8}}));
            }
        }
        Ok(None)
    }
    fn choose(&mut self,anchor:[i32;3],dir:LargeDirection,depth:u32)->AssetResult<Option<StrongholdTopologyPiece>>{
        if !self.weights.iter().any(|((_,_,max,_),n)|*max>0&&n<max){return Ok(None);}
        if let Some(k)=self.imposed.take() && let Some(p)=self.create(k,anchor,dir,depth)?{return Ok(Some(p));}
        let total=self.weights.iter().map(|((_,w,_,_),_)|*w).sum::<u32>();
        for _ in 0..5{
            let mut selected=self.rng.next_bounded(total)? as i32;
            for i in 0..self.weights.len(){
                let((kind,w,max,min_depth),count)=self.weights[i];selected-=w as i32;
                if selected>=0{continue;}
                if (max>0&&count>=max)||depth<min_depth||self.previous==Some(kind){break;}
                if let Some(p)=self.create(kind,anchor,dir,depth)?{
                    self.weights[i].1+=1;self.previous=Some(kind);
                    if max>0&&self.weights[i].1==max{self.weights.remove(i);}
                    return Ok(Some(p));
                }
            }
        }
        self.filler(anchor,dir,depth)
    }
    fn child(&mut self,p:StrongholdTopologyPiece,side:ChildSide,a:i32,b:i32)->AssetResult<()>{
        if p.depth>50{return Ok(());}
        let(anchor,dir)=child_anchor(p.bounds,p.orientation,side,a,b)?;
        let root=P1Box::min(&self.pieces[0].bounds);
        if (i64::from(anchor[0])-i64::from(root[0])).abs()>112||(i64::from(anchor[2])-i64::from(root[2])).abs()>112{return Ok(());}
        if let Some(next)=self.choose(anchor,dir,p.depth+1)?{
            require(self.pieces.len()<65_536,"stronghold generation exceeds bounded piece inventory")?;
            self.pending.push(self.pieces.len());self.pieces.push(next);
        }
        Ok(())
    }
    fn expand(&mut self,i:usize)->AssetResult<()>{
        use StrongholdPieceKind as K;
        use ChildSide::{Forward,Left,Right};
        let p=self.pieces[i];
        match p.kind{
            K::Start=>{self.imposed=Some(StrongholdWeightedKind::FiveCrossing);self.child(p,Forward,1,1)?;}
            K::StairsDown|K::StraightStairsDown|K::ChestCorridor|K::PrisonHall=>self.child(p,Forward,1,1)?,
            K::Straight=>{
                let StrongholdPieceFields::Straight{left,right}=p.fields else{return Err(fail("missing straight flags"));};
                self.child(p,Forward,1,1)?;
                if left{self.child(p,Left,1,2)?;}
                if right{self.child(p,Right,1,2)?;}
            }
            K::LeftTurn|K::RightTurn=>{
                let left=matches!(p.orientation,LargeDirection::North|LargeDirection::East)==(p.kind==K::LeftTurn);
                self.child(p,if left{Left}else{Right},1,1)?;
            }
            K::RoomCrossing=>{self.child(p,Forward,4,1)?;self.child(p,Left,1,4)?;self.child(p,Right,1,4)?;}
            K::FiveCrossing=>{
                let StrongholdPieceFields::FiveCrossing{left_low,left_high,right_low,right_high}=p.fields else{return Err(fail("missing five-crossing flags"));};
                let(low,high)=if matches!(p.orientation,LargeDirection::North|LargeDirection::West){(5,3)}else{(3,5)};
                self.child(p,Forward,5,1)?;
                if left_low{self.child(p,Left,low,1)?;}
                if left_high{self.child(p,Left,high,7)?;}
                if right_low{self.child(p,Right,low,1)?;}
                if right_high{self.child(p,Right,high,7)?;}
            }
            K::PortalRoom=>self.portal=Some(i),
            K::Library|K::FillerCorridor=>{},
        }
        Ok(())
    }
}
/// Build an already eligible Stronghold chunk's start topology with the
/// native retry/vertical-shift order. No portal is forced into a failed
/// attempt. The finite limit is a fail-closed resource bound, not a Java
/// placement rule. Sea level and min Y must be the actual generator values.
pub fn generate_stronghold_topology(world_seed:i64,chunk_x:i32,chunk_z:i32,sea_level:i32,min_y:i32)->AssetResult<StrongholdTopology>{
    require(sea_level>min_y&&i64::from(sea_level)-i64::from(min_y)<=4096,"invalid stronghold generator height context")?;
    let[x,z]=root_chunk_origin(chunk_x,chunk_z)?;
    for attempt in 0..1024u32{
        let mut rng=WorldgenRandom::legacy(0);rng.set_large_feature_seed(world_seed.wrapping_add(i64::from(attempt)),chunk_x,chunk_z);
        let orientation=horizontal_direction(&mut rng)?;
        let lo=[add(x,2)?,64,add(z,2)?];let root=P1Box::half_open(lo,offset(lo,[5,11,5])?)?;
        let start=StrongholdTopologyPiece{kind:StrongholdPieceKind::Start,bounds:root,depth:0,orientation,
            door:StrongholdDoor::Opening,fields:StrongholdPieceFields::Plain};
        let mut b=StrongholdBuilder{rng,pieces:vec![start],pending:Vec::new(),weights:STRONGHOLD_WEIGHTS.into_iter().map(|w|(w,0)).collect(),
            previous:None,imposed:None,portal:None};
        b.expand(0)?;
        while !b.pending.is_empty(){let n=b.rng.next_bounded(b.pending.len() as u32)? as usize;let i=b.pending.remove(n);b.expand(i)?;}
        // Native performs moveBelowSeaLevel even on a discarded attempt.
        let lo=b.pieces.iter().map(|p|P1Box::min(&p.bounds)[1]).min().ok_or_else(||fail("empty stronghold bounds"))?;
        let hi=b.pieces.iter().map(|p|p.bounds.max_exclusive()[1]).max().ok_or_else(||fail("empty stronghold bounds"))?;
        let max_top=add(sea_level,-10)?;
        let mut top=add(add(min_y,hi-lo)?,1)?;
        if top<max_top{top=add(top,b.rng.next_bounded((max_top-top) as u32)? as i32)?;}
        let dy=top.checked_sub(hi-1).ok_or_else(||fail("stronghold vertical offset overflow"))?;
        for p in &mut b.pieces{p.bounds=P1Box::half_open(offset(P1Box::min(&p.bounds),[0,dy,0])?,offset(p.bounds.max_exclusive(),[0,dy,0])?)?;}
        if let Some(portal_index)=b.portal{return Ok(StrongholdTopology{pieces:b.pieces,portal_index,attempts:attempt+1});}
    }
    Err(fail("stronghold portal not selected after bounded 1024 native attempts"))
}

/// Source-native saved piece fields, not inferred from a bounding box.
/// Filler carries its actual Java selfSeed; chest/spawner flags are native.
#[derive(Debug,Clone,Copy)]
pub enum FortressPieceState{
    Plain,Chest{needed:bool},Spawner{placed:bool},EndFiller{self_seed:i32},
}
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum MineshaftType{Normal,Mesa}
impl MineshaftType{
    pub fn support_blocks(self)->[&'static str;3]{match self{
        Self::Normal=>["minecraft:oak_log","minecraft:oak_planks","minecraft:oak_fence"],
        Self::Mesa=>["minecraft:dark_oak_log","minecraft:dark_oak_planks","minecraft:dark_oak_fence"],
    }}
}
/// Mineshaft topology fields from the native recursive constructor. The
/// selected staircase has a concrete projector; room/corridor/crossing
/// postProcess are separate work and are not mislabeled as full placement.
#[derive(Debug,Clone)]
pub enum MineshaftTopologyKind{
    Room{entrances:Vec<P1Box>},
    Corridor{has_rails:bool,spider_corridor:bool,spawner_placed:bool,sections:u8},
    Crossing{two_floors:bool},
    Stairs,
}
#[derive(Debug,Clone)]
pub struct MineshaftTopologyPiece{
    pub bounds:P1Box,pub depth:u32,pub orientation:Option<LargeDirection>,pub kind:MineshaftTopologyKind,
}
#[derive(Debug)]
pub struct MineshaftTopology{
    pub kind:MineshaftType,pub pieces:Vec<MineshaftTopologyPiece>,pub vertical_offset:i32,
}
impl MineshaftTopology{
    pub fn staircase_placement(&self,i:usize)->AssetResult<PlannedLargePiece>{
        let p=self.pieces.get(i).ok_or_else(||fail("mineshaft piece index out of bounds"))?;
        require(matches!(p.kind,MineshaftTopologyKind::Stairs),"selected mineshaft piece is not stairs")?;
        PlannedLargePiece::mineshaft_stairs(p.bounds,p.depth,p.orientation.ok_or_else(||fail("stairs missing direction"))?,self.kind)
    }
    pub fn selected_piece(&self,i:usize)->AssetResult<PlannedLargePiece>{
        let p=self.pieces.get(i).ok_or_else(||fail("mineshaft piece index out of bounds"))?;
        match &p.kind{
            MineshaftTopologyKind::Room{entrances}=>PlannedLargePiece::mineshaft_room(p.bounds,p.depth,self.kind,entrances.clone()),
            MineshaftTopologyKind::Corridor{has_rails,spider_corridor,spawner_placed,sections}=>{
                let dir=p.orientation.ok_or_else(||fail("mineshaft corridor missing direction"))?;
                PlannedLargePiece::mineshaft_corridor(p.bounds,p.depth,dir,self.kind,MineshaftCorridorSpec{has_rails:*has_rails,spider_corridor:*spider_corridor,spawner_placed:*spawner_placed,sections:*sections})
            }
            MineshaftTopologyKind::Crossing{two_floors}=>PlannedLargePiece::mineshaft_crossing(p.bounds,p.depth,self.kind,*two_floors),
            MineshaftTopologyKind::Stairs=>{
                let dir=p.orientation.ok_or_else(||fail("mineshaft stairs missing direction"))?;
                PlannedLargePiece::mineshaft_stairs(p.bounds,p.depth,dir,self.kind)
            }
        }
    }
    pub fn into_placement_plan(&self,assets:&WorldgenAssets)->AssetResult<LargeStructurePlacementPlan>{
        let mut pieces=Vec::with_capacity(self.pieces.len());
        for i in 0..self.pieces.len(){pieces.push(self.selected_piece(i)?);}
        let structure_id=match self.kind{MineshaftType::Normal=>"minecraft:mineshaft",MineshaftType::Mesa=>"minecraft:mineshaft_mesa"};
        LargeStructurePlacementPlan::from_selected_pieces(assets,structure_id,pieces)
    }
}
struct MineshaftBuilder{rng:LegacyWorldgenRandom,pieces:Vec<MineshaftTopologyPiece>}
impl MineshaftBuilder{
    fn clear(&self,b:P1Box)->bool{!self.pieces.iter().any(|p|p.bounds.intersection(b).is_some())}
    fn child(&mut self,anchor:[i32;3],dir:LargeDirection,parent_depth:u32)->AssetResult<Option<P1Box>>{
        if parent_depth>8{return Ok(None);}
        let root=P1Box::min(&self.pieces[0].bounds);
        if (i64::from(anchor[0])-i64::from(root[0])).abs()>80||(i64::from(anchor[2])-i64::from(root[2])).abs()>80{return Ok(None);}
        let roll=self.rng.next_bounded(100)?;
        let(bounds,kind)=if roll>=80{
            let tall=self.rng.next_bounded(4)?==0;
            let b=dir.oriented_bounds(anchor,[-1,0,0],[5,if tall{7}else{3},5])?;
            if !self.clear(b){return Ok(None);}
            (b,MineshaftTopologyKind::Crossing{two_floors:tall})
        }else if roll>=70{
            let b=dir.oriented_bounds(anchor,[0,-5,0],[3,8,9])?;
            if !self.clear(b){return Ok(None);}
            (b,MineshaftTopologyKind::Stairs)
        }else{
            let max=2+self.rng.next_bounded(3)?;
            let mut selected=None;
            for sections in (1..=max).rev(){
                let b=dir.oriented_bounds(anchor,[0,0,0],[3,3,(sections*5) as i32])?;
                if self.clear(b){selected=Some((b,sections as u8));break;}
            }
            let Some((b,sections))=selected else{return Ok(None);};
            let has_rails=self.rng.next_bounded(3)?==0;
            let spider_corridor=!has_rails&&self.rng.next_bounded(23)?==0;
            (b,MineshaftTopologyKind::Corridor{has_rails,spider_corridor,spawner_placed:false,sections})
        };
        require(self.pieces.len()<65_536,"mineshaft generation exceeds bounded piece inventory")?;
        let index=self.pieces.len();
        self.pieces.push(MineshaftTopologyPiece{bounds,depth:parent_depth+1,orientation:Some(dir),kind});
        // Native expands a successful child immediately before returning
        // to its parent (not a shuffled pending queue).
        self.expand(index)?;
        Ok(Some(bounds))
    }
    fn expand(&mut self,i:usize)->AssetResult<()>{
        use LargeDirection as D;
        let p=self.pieces[i].clone();
        let lo=P1Box::min(&p.bounds);let hi=p.bounds.max_exclusive();
        let[x,y,z]=lo;
        let x_left=add(x,-1)?;let z_north=add(z,-1)?;
        match p.kind{
            MineshaftTopologyKind::Room{..}=>{
                let mut entrances=Vec::new();
                let span_y=(hi[1]-y-4).max(1);
                for dir in [D::North,D::South,D::West,D::East]{
                    let span=if matches!(dir,D::North|D::South){hi[0]-x}else{hi[2]-z};
                    let mut n=0;
                    while n<span{
                        n+=self.rng.next_bounded(span as u32)? as i32;if n+3>span{break;}
                        let entry_y=add(add(y,1)?,self.rng.next_bounded(span_y as u32)? as i32)?;
                        let anchor=match dir{
                            D::North=>[add(x,n)?,entry_y,z_north],D::South=>[add(x,n)?,entry_y,hi[2]],
                            D::West=>[x_left,entry_y,add(z,n)?],D::East=>[hi[0],entry_y,add(z,n)?],
                        };
                        if let Some(b)=self.child(anchor,dir,p.depth)?{
                            let mut a=P1Box::min(&b);let mut h=b.max_exclusive();
                            match dir{
                                D::North=>{a[2]=z;h[2]=add(z,2)?;},
                                D::South=>{a[2]=add(hi[2],-2)?;h[2]=hi[2];},
                                D::West=>{a[0]=x;h[0]=add(x,2)?;},
                                D::East=>{a[0]=add(hi[0],-2)?;h[0]=hi[0];},
                            };
                            entrances.push(P1Box::half_open(a,h)?);
                        }
                        n+=4;
                    }
                }
                self.pieces[i].kind=MineshaftTopologyKind::Room{entrances};
            }
            MineshaftTopologyKind::Corridor{..}=>{
                let turn=self.rng.next_bounded(4)?;
                let dir=p.orientation.ok_or_else(||fail("corridor missing direction"))?;
                let yy=add(add(y,-1)?,self.rng.next_bounded(3)? as i32)?;
                let (anchor,child_dir)=match (dir,turn){
                    (D::North,0|1)=>([x,yy,z_north],D::North),(D::South,0|1)=>([x,yy,hi[2]],D::South),
                    (D::West,0|1)=>([x_left,yy,z],D::West),(D::East,0|1)=>([hi[0],yy,z],D::East),
                    (D::North,2)=>([x_left,yy,z],D::West),(D::North,3)=>([hi[0],yy,z],D::East),
                    (D::South,2)=>([x_left,yy,add(hi[2],-4)?],D::West),(D::South,3)=>([hi[0],yy,add(hi[2],-4)?],D::East),
                    (D::West,2)=>([x,yy,z_north],D::North),(D::West,3)=>([x,yy,hi[2]],D::South),
                    (D::East,2)=>([add(hi[0],-4)?,yy,z_north],D::North),(D::East,3)=>([add(hi[0],-4)?,yy,hi[2]],D::South),
                    (_,n)=>return Err(fail(format!("native mineshaft turn draw outside bound: {n}"))),
                };
                self.child(anchor,child_dir,p.depth)?;
                if p.depth<8{
                    if matches!(dir,D::North|D::South){
                        let mut n=add(z,3)?;
                        while i64::from(n)+3<i64::from(hi[2]){
                            let side=self.rng.next_bounded(5)?;
                            if side==0{self.child([x_left,y,n],D::West,p.depth+1)?;}
                            if side==1{self.child([hi[0],y,n],D::East,p.depth+1)?;}
                            n=add(n,5)?;
                        }
                    }else{
                        let mut n=add(x,3)?;
                        while i64::from(n)+3<i64::from(hi[0]){
                            let side=self.rng.next_bounded(5)?;
                            if side==0{self.child([n,y,z_north],D::North,p.depth+1)?;}
                            if side==1{self.child([n,y,hi[2]],D::South,p.depth+1)?;}
                            n=add(n,5)?;
                        }
                    }
                }
            }
            MineshaftTopologyKind::Crossing{two_floors}=>{
                let dir=p.orientation.ok_or_else(||fail("crossing missing direction"))?;
                let north=([add(x,1)?,y,z_north],D::North);let south=([add(x,1)?,y,hi[2]],D::South);
                let west=([x_left,y,add(z,1)?],D::West);let east=([hi[0],y,add(z,1)?],D::East);
                let branches=match dir{D::North=>[north,west,east],D::South=>[south,west,east],
                    D::West=>[north,south,west],D::East=>[north,south,east]};
                for (anchor,dir) in branches{self.child(anchor,dir,p.depth)?;}
                if two_floors{
                    for (mut anchor,dir) in [north,west,east,south]{
                        if self.rng.next_boolean(){anchor[1]=add(y,4)?;self.child(anchor,dir,p.depth)?;}
                    }
                }
            }
            MineshaftTopologyKind::Stairs=>{
                let dir=p.orientation.ok_or_else(||fail("stairs missing direction"))?;
                let anchor=match dir{D::North=>[x,y,z_north],D::South=>[x,y,hi[2]],D::West=>[x_left,y,z],D::East=>[hi[0],y,z]};
                self.child(anchor,dir,p.depth)?;
            }
        }
        Ok(())
    }
}
/// Generate the selected native mineshaft start graph for Normal or Mesa.
/// The Mesa height callback must be the chunk generator's actual
/// WORLD_SURFACE_WG base height at the generated aggregate box center.
pub fn generate_mineshaft_topology(world_seed:i64,chunk_x:i32,chunk_z:i32,kind:MineshaftType,
    sea_level:i32,min_y:i32,mut world_surface_wg:impl FnMut(i32,i32)->AssetResult<i32>)->AssetResult<MineshaftTopology>{
    require(sea_level>min_y&&i64::from(sea_level)-i64::from(min_y)<=4096,"invalid mineshaft generator height context")?;
    let[x,z]=root_chunk_origin(chunk_x,chunk_z)?;
    let mut rng=WorldgenRandom::legacy(0);rng.set_large_feature_seed(world_seed,chunk_x,chunk_z);
    // findGenerationPoint consumes a double before constructing the room.
    rng.next_double();
    let lo=[add(x,2)?,50,add(z,2)?];
    let size=[8+rng.next_bounded(6)? as i32,5+rng.next_bounded(6)? as i32,8+rng.next_bounded(6)? as i32];
    let root=P1Box::half_open(lo,offset(lo,size)?)?;
    let mut b=MineshaftBuilder{rng,pieces:vec![MineshaftTopologyPiece{bounds:root,depth:0,orientation:None,kind:MineshaftTopologyKind::Room{entrances:Vec::new()}}]};
    b.expand(0)?;
    let mut lo=P1Box::min(&root);let mut hi=root.max_exclusive();
    for p in &b.pieces{let l=P1Box::min(&p.bounds);let h=p.bounds.max_exclusive();for i in 0..3{lo[i]=lo[i].min(l[i]);hi[i]=hi[i].max(h[i]);}}
    let dy=match kind{
        MineshaftType::Normal=>{
            let max_top=add(sea_level,-10)?;let mut top=add(add(min_y,hi[1]-lo[1])?,1)?;
            if top<max_top{top=add(top,b.rng.next_bounded((max_top-top) as u32)? as i32)?;}top.checked_sub(hi[1]-1).ok_or_else(||fail("mineshaft vertical offset overflow"))?
        }
        MineshaftType::Mesa=>{
            let center=std::array::from_fn::<_,3,_>(|i|lo[i]+(hi[i]-lo[i])/2);
            let height=world_surface_wg(center[0],center[2])?;
            require(height>=min_y&&i64::from(height)-i64::from(min_y)<=4096,"mesa height outside actual dimension context")?;
            let surface=if height<=sea_level{sea_level}else{add(sea_level,b.rng.next_bounded((height-sea_level+1) as u32)? as i32)?};
            surface.checked_sub(center[1]).ok_or_else(||fail("mesa vertical offset overflow"))?
        }
    };
    for p in &mut b.pieces{
        p.bounds=P1Box::half_open(offset(P1Box::min(&p.bounds),[0,dy,0])?,offset(p.bounds.max_exclusive(),[0,dy,0])?)?;
        if let MineshaftTopologyKind::Room{entrances}=&mut p.kind{
            for e in entrances{*e=P1Box::half_open(offset(P1Box::min(e),[0,dy,0])?,offset(e.max_exclusive(),[0,dy,0])?)?;}
        }
    }
    Ok(MineshaftTopology{kind,pieces:b.pieces,vertical_offset:dy})
}

#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum MonumentRoom{Core,Penthouse,Wing{main_design:bool}}
impl MonumentRoom{
    fn size(self)->[i32;3]{match self{Self::Core=>[16,8,16],Self::Penthouse=>[14,5,14],Self::Wing{..}=>[23,8,21]}}
    fn name(self)->&'static str{match self{Self::Core=>"OceanMonumentCoreRoom",Self::Penthouse=>"OceanMonumentPenthouse",Self::Wing{..}=>"OceanMonumentWingRoom"}}
}
/// Native Monument room connection indices (Direction.get3DDataValue):
/// Down, Up, North, South, West, East. Z is reversed by the room graph.
#[derive(Debug,Clone)]
pub struct MonumentGraphRoom{
    pub index:u16,pub connections:[Option<u16>;6],pub openings:[bool;6],pub claimed:bool,
}
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum MonumentFittedRoom{
    Entry, Core, DoubleXY, DoubleYZ, DoubleZ, DoubleX, DoubleY, SimpleTop,
    Simple{main_design:u8}, Wing{main_design:bool}, Penthouse,
}
#[derive(Debug,Clone)]
pub struct MonumentTopologyPiece{
    pub kind:MonumentFittedRoom,pub bounds:P1Box,pub room_indices:Vec<u16>,
}
#[derive(Debug)]
pub struct MonumentTopology{
    pub building_bounds:P1Box,pub orientation:LargeDirection,pub rooms:BTreeMap<u16,MonumentGraphRoom>,
    pub pieces:Vec<MonumentTopologyPiece>,
}
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct MonumentCellState{
    pub index:u16,pub openings:[bool;6],pub has_up_connection:bool,
}
impl MonumentCellState{
    fn from_graph(rooms:&BTreeMap<u16,MonumentGraphRoom>,id:u16)->AssetResult<Self>{
        let r=rooms.get(&id).ok_or_else(||fail("missing monument room definition"))?;
        Ok(Self{index:r.index,openings:r.openings,has_up_connection:r.connections[MUP].is_some()})
    }
    fn count_openings(self)->usize{self.openings.into_iter().filter(|&v|v).count()}
}
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum MonumentFittedSpec{
    Entry(MonumentCellState),
    Simple{cell:MonumentCellState,main_design:u8},
    SimpleTop(MonumentCellState),
    DoubleX{base:MonumentCellState,east:MonumentCellState},
    DoubleY{base:MonumentCellState,up:MonumentCellState},
    DoubleZ{base:MonumentCellState,north:MonumentCellState},
    DoubleXY{base:MonumentCellState,east:MonumentCellState,up:MonumentCellState,east_up:MonumentCellState},
    DoubleYZ{base:MonumentCellState,north:MonumentCellState,up:MonumentCellState,north_up:MonumentCellState},
}
impl MonumentFittedSpec{
    fn size(self)->[i32;3]{match self{
        Self::Entry(_)|Self::Simple{..}|Self::SimpleTop(_)=>[8,4,8],
        Self::DoubleX{..}=>[16,4,8],Self::DoubleY{..}=>[8,8,8],Self::DoubleZ{..}=>[8,4,16],
        Self::DoubleXY{..}=>[16,8,8],Self::DoubleYZ{..}=>[8,8,16],
    }}
    fn name(self)->&'static str{match self{
        Self::Entry(_)=>"OceanMonumentEntryRoom",Self::Simple{..}=>"OceanMonumentSimpleRoom",
        Self::SimpleTop(_)=>"OceanMonumentSimpleTopRoom",Self::DoubleX{..}=>"OceanMonumentDoubleXRoom",
        Self::DoubleY{..}=>"OceanMonumentDoubleYRoom",Self::DoubleZ{..}=>"OceanMonumentDoubleZRoom",
        Self::DoubleXY{..}=>"OceanMonumentDoubleXYRoom",Self::DoubleYZ{..}=>"OceanMonumentDoubleYZRoom",
    }}
}
impl MonumentTopology{
    pub fn building_placement(&self)->AssetResult<PlannedLargePiece>{
        PlannedLargePiece::monument_building(self.building_bounds,self.orientation)
    }
    /// Exact native projector for every fitted room, core, wing, and penthouse.
    pub fn selected_piece(&self,i:usize)->AssetResult<PlannedLargePiece>{
        let p=self.pieces.get(i).ok_or_else(||fail("monument selected room index out of bounds"))?;
        let cell=|slot:usize|->AssetResult<MonumentCellState>{
            let id=*p.room_indices.get(slot).ok_or_else(||fail("monument room index slot missing"))?;
            MonumentCellState::from_graph(&self.rooms,id)
        };
        match p.kind{
            MonumentFittedRoom::Core=>PlannedLargePiece::monument_room(p.bounds,1,self.orientation,MonumentRoom::Core),
            MonumentFittedRoom::Wing{main_design}=>PlannedLargePiece::monument_room(p.bounds,1,self.orientation,MonumentRoom::Wing{main_design}),
            MonumentFittedRoom::Penthouse=>PlannedLargePiece::monument_room(p.bounds,1,self.orientation,MonumentRoom::Penthouse),
            MonumentFittedRoom::Entry=>PlannedLargePiece::monument_fitted(p.bounds,1,self.orientation,MonumentFittedSpec::Entry(cell(0)?)),
            MonumentFittedRoom::Simple{main_design}=>{
                require(main_design<3,"monument simple room design out of range")?;
                PlannedLargePiece::monument_fitted(p.bounds,1,self.orientation,MonumentFittedSpec::Simple{cell:cell(0)?,main_design})
            }
            MonumentFittedRoom::SimpleTop=>PlannedLargePiece::monument_fitted(p.bounds,1,self.orientation,MonumentFittedSpec::SimpleTop(cell(0)?)),
            MonumentFittedRoom::DoubleX=>PlannedLargePiece::monument_fitted(p.bounds,1,self.orientation,
                MonumentFittedSpec::DoubleX{base:cell(0)?,east:cell(1)?}),
            MonumentFittedRoom::DoubleY=>PlannedLargePiece::monument_fitted(p.bounds,1,self.orientation,
                MonumentFittedSpec::DoubleY{base:cell(0)?,up:cell(1)?}),
            MonumentFittedRoom::DoubleZ=>PlannedLargePiece::monument_fitted(p.bounds,1,self.orientation,
                MonumentFittedSpec::DoubleZ{base:cell(0)?,north:cell(1)?}),
            MonumentFittedRoom::DoubleXY=>PlannedLargePiece::monument_fitted(p.bounds,1,self.orientation,
                MonumentFittedSpec::DoubleXY{base:cell(0)?,east:cell(1)?,up:cell(2)?,east_up:cell(3)?}),
            MonumentFittedRoom::DoubleYZ=>PlannedLargePiece::monument_fitted(p.bounds,1,self.orientation,
                MonumentFittedSpec::DoubleYZ{base:cell(0)?,north:cell(1)?,up:cell(2)?,north_up:cell(3)?}),
        }
    }
    /// Complete Ocean Monument placement plan: outer MonumentBuilding shell
    /// followed by all fitted interior rooms, both wings, and penthouse.
    pub fn into_placement_plan(&self,assets:&WorldgenAssets)->AssetResult<LargeStructurePlacementPlan>{
        let mut pieces=Vec::with_capacity(self.pieces.len()+1);
        pieces.push(self.building_placement()?);
        for i in 0..self.pieces.len(){pieces.push(self.selected_piece(i)?);}
        LargeStructurePlacementPlan::from_selected_pieces(assets,"minecraft:monument",pieces)
    }
}
const MDOWN:usize=0;const MUP:usize=1;const MNORTH:usize=2;const MSOUTH:usize=3;const MWEST:usize=4;const MEAST:usize=5;
const MOPPOSITE:[usize;6]=[MUP,MDOWN,MSOUTH,MNORTH,MEAST,MWEST];
fn monument_room_index(x:u16,y:u16,z:u16)->u16{25*y+5*z+x}
fn monument_add_room(rooms:&mut BTreeMap<u16,MonumentGraphRoom>,index:u16,claimed:bool){
    rooms.insert(index,MonumentGraphRoom{index,connections:[None;6],openings:[false;6],claimed});
}
fn monument_connect(rooms:&mut BTreeMap<u16,MonumentGraphRoom>,a:u16,dir:usize,b:u16)->AssetResult<()>{
    rooms.get_mut(&a).ok_or_else(||fail("missing monument room endpoint"))?.connections[dir]=Some(b);
    rooms.get_mut(&b).ok_or_else(||fail("missing monument room endpoint"))?.connections[MOPPOSITE[dir]]=Some(a);
    Ok(())
}
fn monument_open(rooms:&mut BTreeMap<u16,MonumentGraphRoom>,a:u16,dir:usize,b:u16,value:bool)->AssetResult<()>{
    rooms.get_mut(&a).ok_or_else(||fail("missing monument room endpoint"))?.openings[dir]=value;
    rooms.get_mut(&b).ok_or_else(||fail("missing monument room endpoint"))?.openings[MOPPOSITE[dir]]=value;
    Ok(())
}
fn monument_room_bounds(transform:TemplateTransform,anchor:u16,size:[i32;3])->AssetResult<P1Box>{
    let lo=[9+i32::from(anchor%5)*8,i32::from(anchor/25)*4,22+i32::from((anchor/5)%5)*8];
    monument_corners(transform,lo,offset(lo,[size[0]*8-1,size[1]*4-1,size[2]*8-1])?)
}
fn monument_corners(transform:TemplateTransform,a:[i32;3],b:[i32;3])->AssetResult<P1Box>{
    let a=transform.block(a)?;let b=transform.block(b)?;
    P1Box::from_inclusive(std::array::from_fn(|i|a[i].min(b[i])),std::array::from_fn(|i|a[i].max(b[i])))
}
fn monument_find_source(rooms:&BTreeMap<u16,MonumentGraphRoom>,start:u16)->AssetResult<bool>{
    // Native DFS is a directed opening reachability query with a fresh
    // scan index per call. BFS gives the identical predicate, no RNG.
    let mut queue=vec![start];let mut seen=BTreeSet::new();
    while let Some(i)=queue.pop(){
        if i==2{return Ok(true);}
        if !seen.insert(i){continue;}
        let r=rooms.get(&i).ok_or_else(||fail("dangling monument connection"))?;
        for d in 0..6{if r.openings[d]{queue.push(r.connections[d].ok_or_else(||fail("open monument door lacks neighbor"))?);}}
    }
    Ok(false)
}
fn monument_link(rooms:&BTreeMap<u16,MonumentGraphRoom>,i:u16,dir:usize)->Option<u16>{
    let r=rooms.get(&i)?;if !r.openings[dir]{return None;}
    let n=r.connections[dir]?;
    (!rooms.get(&n)?.claimed).then_some(n)
}
fn monument_fit(rooms:&BTreeMap<u16,MonumentGraphRoom>,i:u16)->(MonumentFittedRoom,[i32;3],Vec<u16>){
    use MonumentFittedRoom as F;
    let east=monument_link(rooms,i,MEAST);
    let north=monument_link(rooms,i,MNORTH);
    let up=monument_link(rooms,i,MUP);
    if let (Some(e),Some(u))=(east,up) && let Some(eu)=monument_link(rooms,e,MUP){return (F::DoubleXY,[2,2,1],vec![i,e,u,eu]);}
    if let (Some(n),Some(u))=(north,up) && let Some(nu)=monument_link(rooms,n,MUP){return (F::DoubleYZ,[1,2,2],vec![i,n,u,nu]);}
    if let Some(n)=north{return (F::DoubleZ,[1,1,2],vec![i,n]);}
    if let Some(e)=east{return (F::DoubleX,[2,1,1],vec![i,e]);}
    if let Some(u)=up{return (F::DoubleY,[1,2,1],vec![i,u]);}
    // The seventh fitter always fits; its constructor alone consumes
    // the main-design RNG draw. Down may be open in a sponge top room.
    if [MWEST,MEAST,MNORTH,MSOUTH,MUP].into_iter().all(|d|!rooms[&i].openings[d]){return (F::SimpleTop,[1,1,1],vec![i]);}
    (F::Simple{main_design:0},[1,1,1],vec![i])
}
/// Native selected-chunk Monument constructor: build room graph, preserve
/// source reachability when closing openings, apply the seven fitters in
/// their constructor order, then append both wings and penthouse. Caller
/// must have admitted the actual surrounding required biome tag and
/// native generation-point predicate. This returns topology, not all
/// MonumentBuilding.postProcess writes.
pub fn generate_ocean_monument_topology(world_seed:i64,chunk_x:i32,chunk_z:i32)->AssetResult<MonumentTopology>{
    let[x,z]=root_chunk_origin(chunk_x,chunk_z)?;
    let mut rng=WorldgenRandom::legacy(0);rng.set_large_feature_seed(world_seed,chunk_x,chunk_z);
    let orientation=horizontal_direction(&mut rng)?;
    let lo=[add(x,-29)?,39,add(z,-29)?];
    let building_bounds=P1Box::half_open(lo,offset(lo,[58,23,58])?)?;
    let transform=orientation.coordinate_transform(building_bounds);
    let mut rooms=BTreeMap::new();
    for y in 0..=1{for x in 0..5{for z in 0..4{monument_add_room(&mut rooms,monument_room_index(x,y,z),false);}}}
    for x in 1..4{for z in 0..2{monument_add_room(&mut rooms,monument_room_index(x,2,z),false);}}
    let order=rooms.keys().copied().collect::<Vec<_>>();
    for &i in &order{
        let x=i32::from(i%5);let y=i32::from(i/25);let z=i32::from((i/5)%5);
        for (d,delta) in [[0,-1,0],[0,1,0],[0,0,1],[0,0,-1],[-1,0,0],[1,0,0]].into_iter().enumerate(){
            let[a,b,c]=[x+delta[0],y+delta[1],z+delta[2]];
            if !(0..5).contains(&a)||!(0..3).contains(&b)||!(0..5).contains(&c){continue;}
            let n=monument_room_index(a as u16,b as u16,c as u16);
            if rooms.contains_key(&n){monument_connect(&mut rooms,i,d,n)?;}
        }
    }
    for i in [1003,1001,1002]{monument_add_room(&mut rooms,i,true);}
    monument_connect(&mut rooms,52,MUP,1003)?;
    monument_connect(&mut rooms,25,MSOUTH,1001)?;
    monument_connect(&mut rooms,29,MSOUTH,1002)?;
    let core=monument_room_index(rng.next_bounded(4)? as u16,0,2);
    let core_rooms=vec![core,core+1,core+5,core+6,core+25,core+26,core+30,core+31];
    for &i in &core_rooms{rooms.get_mut(&i).ok_or_else(||fail("missing monument core room"))?.claimed=true;}
    // Native updates all grid openings and the special top connector,
    // not the two wing connectors' reverse opening arrays.
    for i in order.iter().copied().chain(std::iter::once(1003)){
        let r=rooms.get_mut(&i).ok_or_else(||fail("missing graph room"))?;
        r.openings=r.connections.map(|n|n.is_some());
    }
    let mut shuffled=order;
    for n in (2..=shuffled.len()).rev(){let j=rng.next_bounded(n as u32)? as usize;shuffled.swap(n-1,j);}
    for &i in &shuffled{
        let mut removed=0;
        for _ in 0..5{
            if removed>=2{break;}
            let d=rng.next_bounded(6)? as usize;
            let r=&rooms[&i];if !r.openings[d]{continue;}
            let n=r.connections[d].ok_or_else(||fail("opening lacks monument room"))?;
            monument_open(&mut rooms,i,d,n,false)?;
            if monument_find_source(&rooms,i)?&&monument_find_source(&rooms,n)?{removed+=1;}
            else{monument_open(&mut rooms,i,d,n,true)?;}
        }
    }
    rooms.get_mut(&2).ok_or_else(||fail("missing monument entry"))?.claimed=true;
    let mut pieces=vec![
        MonumentTopologyPiece{kind:MonumentFittedRoom::Entry,bounds:monument_room_bounds(transform,2,[1,1,1])?,room_indices:vec![2]},
        MonumentTopologyPiece{kind:MonumentFittedRoom::Core,bounds:monument_room_bounds(transform,core,[2,2,2])?,room_indices:core_rooms},
    ];
    for i in shuffled{
        if rooms[&i].claimed{continue;}
        let(mut kind,size,ids)=monument_fit(&rooms,i);
        if matches!(kind,MonumentFittedRoom::Simple{..}){kind=MonumentFittedRoom::Simple{main_design:rng.next_bounded(3)? as u8};}
        for &n in &ids{let r=rooms.get_mut(&n).ok_or_else(||fail("missing fitted monument room"))?;require(!r.claimed,"overlapping monument room fit")?;r.claimed=true;}
        pieces.push(MonumentTopologyPiece{kind,bounds:monument_room_bounds(transform,i,size)?,room_indices:ids});
    }
    let wing=rng.next_int();
    for (n,a,b) in [(wing,[1,1,1],[23,8,21]),(wing.wrapping_add(1),[34,1,1],[56,8,21])]{
        pieces.push(MonumentTopologyPiece{kind:MonumentFittedRoom::Wing{main_design:n&1!=0},bounds:monument_corners(transform,a,b)?,room_indices:Vec::new()});
    }
    pieces.push(MonumentTopologyPiece{kind:MonumentFittedRoom::Penthouse,bounds:monument_corners(transform,[22,13,22],[35,17,35])?,room_indices:Vec::new()});
    require(rooms.values().all(|r|r.claimed),"monument fitter left unclaimed rooms")?;
    Ok(MonumentTopology{building_bounds,orientation,rooms,pieces})
}

// WoodlandMansionPieces.MansionGrid's 11x11 integer grid; out-of-bounds
// always returns the native blocked value 5, and writes outside are ignored.
#[derive(Debug,Clone)]
pub struct MansionSimpleGrid { cells:[[u32;11];11] }
impl MansionSimpleGrid{
    fn new()->Self{Self{cells:[[0;11];11]}}
    pub fn get(&self,x:i32,z:i32)->u32{
        if (0..11).contains(&x)&&(0..11).contains(&z){self.cells[z as usize][x as usize]}else{5}
    }
    fn set(&mut self,x:i32,z:i32,value:u32){if (0..11).contains(&x)&&(0..11).contains(&z){self.cells[z as usize][x as usize]=value;}}
    fn rect(&mut self,x:i32,z:i32,x2:i32,z2:i32,value:u32){for j in z..=z2{for i in x..=x2{self.set(i,j,value);}}}
    fn set_if(&mut self,x:i32,z:i32,expected:u32,value:u32){if self.get(x,z)==expected{self.set(x,z,value);}}
    fn house(&self,x:i32,z:i32)->bool{(1..=4).contains(&self.get(x,z))}
    fn edges_to(&self,x:i32,z:i32,value:u32)->bool{[(1,0),(-1,0),(0,1),(0,-1)].into_iter().any(|(a,b)|self.get(x+a,z+b)==value)}
}
pub const MANSION_ROOM_ID_MASK:u32=65_535;
pub const MANSION_ROOM_SIZE_MASK:u32=983_040;
pub const MANSION_ROOM_1X1:u32=65_536;
pub const MANSION_ROOM_1X2:u32=131_072;
pub const MANSION_ROOM_2X2:u32=262_144;
pub const MANSION_ROOM_ORIGIN:u32=1_048_576;
pub const MANSION_ROOM_DOOR:u32=2_097_152;
pub const MANSION_ROOM_STAIRS:u32=4_194_304;
pub const MANSION_ROOM_LANDING:u32=8_388_608;
#[derive(Debug)]
pub struct MansionGridTopology{
    pub rotation:BlockRotation,pub base_grid:MansionSimpleGrid,pub third_floor_grid:MansionSimpleGrid,
    pub floor_rooms:[MansionSimpleGrid;3],rng_after_grid:LegacyWorldgenRandom,
}
impl MansionGridTopology{
    /// Exact continuing start stream after the three floor room pairing
    /// passes. A native-equivalent MansionPiecePlacer must consume this
    /// stream in the source order, not reseed it or guess template names.
    pub fn into_placement_rng(self)->LegacyWorldgenRandom{self.rng_after_grid}
    /// Run Mojang's `MansionPiecePlacer::createMansion` across the 3-floor
    /// `MansionGrid` to emit exact chunk-clippable template intents.
    pub fn into_placement_plan(self,assets:&WorldgenAssets,start_pos:[i32;3])->AssetResult<LargeStructurePlacementPlan>{
        place_woodland_mansion(assets,self,start_pos)
    }
}
fn mansion_counterclockwise(dir:LargeDirection)->LargeDirection{
    match dir{LargeDirection::North=>LargeDirection::West,LargeDirection::West=>LargeDirection::South,
        LargeDirection::South=>LargeDirection::East,LargeDirection::East=>LargeDirection::North}
}
fn mansion_rotate_dir(rot:BlockRotation,dir:LargeDirection)->LargeDirection{
    match rot{
        BlockRotation::None=>dir,
        BlockRotation::Clockwise90=>mansion_clockwise(dir),
        BlockRotation::Clockwise180=>mansion_opposite(dir),
        BlockRotation::Counterclockwise90=>mansion_counterclockwise(dir),
    }
}
fn mansion_combine_rot(a:BlockRotation,b:BlockRotation)->BlockRotation{
    let idx=|r|match r{BlockRotation::None=>0usize,BlockRotation::Clockwise90=>1,BlockRotation::Clockwise180=>2,BlockRotation::Counterclockwise90=>3};
    [BlockRotation::None,BlockRotation::Clockwise90,BlockRotation::Clockwise180,BlockRotation::Counterclockwise90][(idx(a)+idx(b))%4]
}
fn mansion_pos_rel(pos:[i32;3],dir:LargeDirection,dist:i32)->AssetResult<[i32;3]>{
    let[dx,dz]=mansion_step(dir);
    let ox=dx.checked_mul(dist).ok_or_else(||fail("mansion relative x overflow"))?;
    let oz=dz.checked_mul(dist).ok_or_else(||fail("mansion relative z overflow"))?;
    Ok([add(pos[0],ox)?,pos[1],add(pos[2],oz)?])
}
fn mansion_pos_above(pos:[i32;3],dy:i32)->AssetResult<[i32;3]>{Ok([pos[0],add(pos[1],dy)?,pos[2]])}
fn mansion_pos_rotate(pos:[i32;3],rot:BlockRotation)->AssetResult<[i32;3]>{
    let neg=|v:i32|v.checked_neg().ok_or_else(||fail("mansion rotate overflow"));
    match rot{
        BlockRotation::None=>Ok(pos),
        BlockRotation::Clockwise90=>Ok([neg(pos[2])?,pos[1],pos[0]]),
        BlockRotation::Clockwise180=>Ok([neg(pos[0])?,pos[1],neg(pos[2])?]),
        BlockRotation::Counterclockwise90=>Ok([pos[2],pos[1],neg(pos[0])?]),
    }
}
fn mansion_zero_with_transform(pos:[i32;3],mirror:BlockMirror,rot:BlockRotation,size_x:i32,size_z:i32)->AssetResult<[i32;3]>{
    let sx=size_x-1;let sz=size_z-1;
    let mx=if mirror==BlockMirror::FrontBack{sx}else{0};
    let mz=if mirror==BlockMirror::LeftRight{sz}else{0};
    let(dx,dz)=match rot{
        BlockRotation::None=>(mx,mz),
        BlockRotation::Clockwise90=>(sz-mz,mx),
        BlockRotation::Clockwise180=>(sx-mx,sz-mz),
        BlockRotation::Counterclockwise90=>(mz,sx-mx),
    };
    Ok([add(pos[0],dx)?,pos[1],add(pos[2],dz)?])
}
#[derive(Clone,Copy,PartialEq,Eq)]
enum MansionDoorDir{Horizontal(LargeDirection),Up}
struct MansionPlacementData{pos:[i32;3],rot:BlockRotation,wall_type:&'static str}
struct MansionPlacer<'a>{
    assets:&'a WorldgenAssets,
    rng:LegacyWorldgenRandom,
    start_x:i32,
    start_y:i32,
    pieces:Vec<PlannedLargePiece>,
}
impl<'a> MansionPlacer<'a>{
    fn add_piece(&mut self,name:&str,origin:[i32;3],rotation:BlockRotation,mirror:BlockMirror)->AssetResult<()>{
        let full=format!("minecraft:woodland_mansion/{name}");
        let piece=PlannedLargePiece::mansion_template(self.assets,&full,TemplateTransform{origin,pivot:[0;3],mirror,rotation})?;
        self.pieces.push(piece);Ok(())
    }
    fn entrance(&mut self,data:&mut MansionPlacementData)->AssetResult<()>{
        let west=mansion_rotate_dir(data.rot,LargeDirection::West);
        self.add_piece("entrance",mansion_pos_rel(data.pos,west,9)?,data.rot,BlockMirror::None)?;
        data.pos=mansion_pos_rel(data.pos,mansion_rotate_dir(data.rot,LargeDirection::South),16)?;
        Ok(())
    }
    fn traverse_wall_piece(&mut self,data:&mut MansionPlacementData)->AssetResult<()>{
        let pos=mansion_pos_rel(data.pos,mansion_rotate_dir(data.rot,LargeDirection::East),7)?;
        self.add_piece(data.wall_type,pos,data.rot,BlockMirror::None)?;
        data.pos=mansion_pos_rel(data.pos,mansion_rotate_dir(data.rot,LargeDirection::South),8)?;
        Ok(())
    }
    fn traverse_turn(&mut self,data:&mut MansionPlacementData)->AssetResult<()>{
        data.pos=mansion_pos_rel(data.pos,mansion_rotate_dir(data.rot,LargeDirection::South),-1)?;
        self.add_piece("wall_corner",data.pos,data.rot,BlockMirror::None)?;
        data.pos=mansion_pos_rel(data.pos,mansion_rotate_dir(data.rot,LargeDirection::South),-7)?;
        data.pos=mansion_pos_rel(data.pos,mansion_rotate_dir(data.rot,LargeDirection::West),-6)?;
        data.rot=mansion_combine_rot(data.rot,BlockRotation::Clockwise90);
        Ok(())
    }
    fn traverse_inner_turn(&mut self,data:&mut MansionPlacementData)->AssetResult<()>{
        data.pos=mansion_pos_rel(data.pos,mansion_rotate_dir(data.rot,LargeDirection::South),6)?;
        data.pos=mansion_pos_rel(data.pos,mansion_rotate_dir(data.rot,LargeDirection::East),8)?;
        data.rot=mansion_combine_rot(data.rot,BlockRotation::Counterclockwise90);
        Ok(())
    }
    fn traverse_outer_walls(&mut self,data:&mut MansionPlacementData,grid:&MansionSimpleGrid,start_dir:LargeDirection,
        start:[i32;2],end:[i32;2])->AssetResult<()>{
        let [sx,sy]=start;let [end_x,end_y]=end;
        let mut x=sx;let mut y=sy;let mut dir=start_dir;
        for _ in 0..4096{
            let[dx,dz]=mansion_step(dir);
            if !grid.house(x+dx,y+dz){
                self.traverse_turn(data)?;
                dir=mansion_clockwise(dir);
                if x!=end_x||y!=end_y||dir!=start_dir{self.traverse_wall_piece(data)?;}
            }else{
                let ccw=mansion_counterclockwise(dir);
                let[cx,cz]=mansion_step(ccw);
                if grid.house(x+dx+cx,y+dz+cz){
                    self.traverse_inner_turn(data)?;
                    x+=dx;y+=dz;dir=ccw;
                }else{
                    x+=dx;y+=dz;
                    if x!=end_x||y!=end_y||dir!=start_dir{self.traverse_wall_piece(data)?;}
                }
            }
            if x==end_x&&y==end_y&&dir==start_dir{return Ok(());}
        }
        Err(fail("mansion outer wall traversal did not close"))
    }
    fn grid_cell_pos(&self,origin:[i32;3],rot:BlockRotation,gx:i32,gy:i32)->AssetResult<[i32;3]>{
        let p=mansion_pos_rel(origin,mansion_rotate_dir(rot,LargeDirection::South),8+(gy-self.start_y)*8)?;
        mansion_pos_rel(p,mansion_rotate_dir(rot,LargeDirection::East),(gx-self.start_x)*8)
    }
    fn create_roof(&mut self,origin:[i32;3],rot:BlockRotation,grid:&MansionSimpleGrid,above:Option<&MansionSimpleGrid>)->AssetResult<()>{
        use BlockRotation::{Clockwise90 as CW90,Clockwise180 as CW180,Counterclockwise90 as CCW90};
        use LargeDirection::{East,North,South,West};
        let rot_e=mansion_rotate_dir(rot,East);let rot_w=mansion_rotate_dir(rot,West);
        let rot_s=mansion_rotate_dir(rot,South);let rot_n=mansion_rotate_dir(rot,North);
        for y in 0..11{for x in 0..11{
            let p=self.grid_cell_pos(origin,rot,x,y)?;
            let has_above=above.is_some_and(|g|g.house(x,y));
            if grid.house(x,y)&&!has_above{
                self.add_piece("roof",mansion_pos_above(p,3)?,rot,BlockMirror::None)?;
                if !grid.house(x+1,y){self.add_piece("roof_front",mansion_pos_rel(p,rot_e,6)?,rot,BlockMirror::None)?;}
                if !grid.house(x-1,y){
                    let q=mansion_pos_rel(p,rot_s,7)?;
                    self.add_piece("roof_front",q,mansion_combine_rot(rot,CW180),BlockMirror::None)?;
                }
                if !grid.house(x,y-1){self.add_piece("roof_front",mansion_pos_rel(p,rot_w,1)?,mansion_combine_rot(rot,CCW90),BlockMirror::None)?;}
                if !grid.house(x,y+1){
                    let q=mansion_pos_rel(mansion_pos_rel(p,rot_e,6)?,rot_s,6)?;
                    self.add_piece("roof_front",q,mansion_combine_rot(rot,CW90),BlockMirror::None)?;
                }
            }
        }}
        if let Some(above_grid)=above{
            for y in 0..11{for x in 0..11{
                let p=self.grid_cell_pos(origin,rot,x,y)?;
                if grid.house(x,y)&&above_grid.house(x,y){
                    if !grid.house(x+1,y){self.add_piece("small_wall",mansion_pos_rel(p,rot_e,7)?,rot,BlockMirror::None)?;}
                    if !grid.house(x-1,y){
                        let q=mansion_pos_rel(mansion_pos_rel(p,rot_w,1)?,rot_s,6)?;
                        self.add_piece("small_wall",q,mansion_combine_rot(rot,CW180),BlockMirror::None)?;
                    }
                    if !grid.house(x,y-1){self.add_piece("small_wall",mansion_pos_rel(p,rot_n,1)?,mansion_combine_rot(rot,CCW90),BlockMirror::None)?;}
                    if !grid.house(x,y+1){
                        let q=mansion_pos_rel(mansion_pos_rel(p,rot_e,6)?,rot_s,7)?;
                        self.add_piece("small_wall",q,mansion_combine_rot(rot,CW90),BlockMirror::None)?;
                    }
                    if !grid.house(x+1,y){
                        if !grid.house(x,y-1){
                            let q=mansion_pos_rel(mansion_pos_rel(p,rot_e,7)?,rot_n,2)?;
                            self.add_piece("small_wall_corner",q,rot,BlockMirror::None)?;
                        }
                        if !grid.house(x,y+1){
                            let q=mansion_pos_rel(mansion_pos_rel(p,rot_e,8)?,rot_s,7)?;
                            self.add_piece("small_wall_corner",q,mansion_combine_rot(rot,CW90),BlockMirror::None)?;
                        }
                    }
                    if !grid.house(x-1,y){
                        if !grid.house(x,y-1){
                            let q=mansion_pos_rel(mansion_pos_rel(p,rot_w,2)?,rot_n,1)?;
                            self.add_piece("small_wall_corner",q,mansion_combine_rot(rot,CCW90),BlockMirror::None)?;
                        }
                        if !grid.house(x,y+1){
                            let q=mansion_pos_rel(mansion_pos_rel(p,rot_w,1)?,rot_s,8)?;
                            self.add_piece("small_wall_corner",q,mansion_combine_rot(rot,CW180),BlockMirror::None)?;
                        }
                    }
                }
            }}
        }
        for y in 0..11{for x in 0..11{
            let p=self.grid_cell_pos(origin,rot,x,y)?;
            let has_above=above.is_some_and(|g|g.house(x,y));
            if grid.house(x,y)&&!has_above{
                if !grid.house(x+1,y){
                    let q=mansion_pos_rel(p,rot_e,6)?;
                    if !grid.house(x,y+1){self.add_piece("roof_corner",mansion_pos_rel(q,rot_s,6)?,rot,BlockMirror::None)?;}
                    else if grid.house(x+1,y+1){self.add_piece("roof_inner_corner",mansion_pos_rel(q,rot_s,5)?,rot,BlockMirror::None)?;}
                    if !grid.house(x,y-1){self.add_piece("roof_corner",q,mansion_combine_rot(rot,CCW90),BlockMirror::None)?;}
                    else if grid.house(x+1,y-1){
                        let r=mansion_pos_rel(mansion_pos_rel(p,rot_e,9)?,rot_n,2)?;
                        self.add_piece("roof_inner_corner",r,mansion_combine_rot(rot,CW90),BlockMirror::None)?;
                    }
                }
                if !grid.house(x-1,y){
                    if !grid.house(x,y+1){self.add_piece("roof_corner",mansion_pos_rel(p,rot_s,6)?,mansion_combine_rot(rot,CW90),BlockMirror::None)?;}
                    else if grid.house(x-1,y+1){
                        let r=mansion_pos_rel(mansion_pos_rel(p,rot_s,8)?,rot_w,3)?;
                        self.add_piece("roof_inner_corner",r,mansion_combine_rot(rot,CCW90),BlockMirror::None)?;
                    }
                    if !grid.house(x,y-1){self.add_piece("roof_corner",p,mansion_combine_rot(rot,CW180),BlockMirror::None)?;}
                    else if grid.house(x-1,y-1){
                        self.add_piece("roof_inner_corner",mansion_pos_rel(p,rot_s,1)?,mansion_combine_rot(rot,CW180),BlockMirror::None)?;
                    }
                }
            }
        }}
        Ok(())
    }
    fn room_1x1_name(&mut self,floor:usize)->AssetResult<String>{
        let n=1+self.rng.next_bounded(5)?;
        Ok(if floor==0{format!("1x1_a{n}")}else{format!("1x1_b{n}")})
    }
    fn room_1x1_secret_name(&mut self)->AssetResult<String>{Ok(format!("1x1_as{}",1+self.rng.next_bounded(4)?))}
    fn room_1x2_side_name(&mut self,floor:usize,is_stairs:bool)->AssetResult<String>{
        if floor==0{Ok(format!("1x2_a{}",1+self.rng.next_bounded(9)?))}
        else if is_stairs{Ok("1x2_c_stairs".to_owned())}
        else{Ok(format!("1x2_c{}",1+self.rng.next_bounded(4)?))}
    }
    fn room_1x2_front_name(&mut self,floor:usize,is_stairs:bool)->AssetResult<String>{
        if floor==0{Ok(format!("1x2_b{}",1+self.rng.next_bounded(5)?))}
        else if is_stairs{Ok("1x2_d_stairs".to_owned())}
        else{Ok(format!("1x2_d{}",1+self.rng.next_bounded(5)?))}
    }
    fn room_1x2_secret_name(&mut self,floor:usize)->AssetResult<String>{
        if floor==0{Ok(format!("1x2_s{}",1+self.rng.next_bounded(2)?))}
        else{Ok(format!("1x2_se{}",1+self.rng.next_bounded(1)?))}
    }
    fn room_2x2_name(&mut self,floor:usize)->AssetResult<String>{
        if floor==0{Ok(format!("2x2_a{}",1+self.rng.next_bounded(4)?))}
        else{Ok(format!("2x2_b{}",1+self.rng.next_bounded(5)?))}
    }
    fn add_room_1x1(&mut self,pos:[i32;3],rot:BlockRotation,door:Option<MansionDoorDir>,floor:usize)->AssetResult<()>{
        let mut r=BlockRotation::None;
        let mut name=self.room_1x1_name(floor)?;
        match door{
            Some(MansionDoorDir::Horizontal(LargeDirection::East))=>{}
            Some(MansionDoorDir::Horizontal(LargeDirection::North))=>{r=mansion_combine_rot(r,BlockRotation::Counterclockwise90);}
            Some(MansionDoorDir::Horizontal(LargeDirection::West))=>{r=mansion_combine_rot(r,BlockRotation::Clockwise180);}
            Some(MansionDoorDir::Horizontal(LargeDirection::South))=>{r=mansion_combine_rot(r,BlockRotation::Clockwise90);}
            Some(MansionDoorDir::Up)|None=>{name=self.room_1x1_secret_name()?;}
        }
        let off=mansion_zero_with_transform([1,0,0],BlockMirror::None,r,7,7)?;
        r=mansion_combine_rot(r,rot);
        let off=mansion_pos_rotate(off,rot)?;
        let out=[add(pos[0],off[0])?,pos[1],add(pos[2],off[2])?];
        self.add_piece(&name,out,r,BlockMirror::None)
    }
    fn add_room_1x2(&mut self,pos:[i32;3],rot:BlockRotation,dir2:LargeDirection,door:MansionDoorDir,floor:usize,is_stairs:bool)->AssetResult<()>{
        use BlockMirror::{FrontBack,LeftRight,None as MNone};
        use BlockRotation::{Clockwise90 as CW90,Clockwise180 as CW180,Counterclockwise90 as CCW90};
        use LargeDirection::{East,North,South,West};
        let rot_e=mansion_rotate_dir(rot,East);let rot_w=mansion_rotate_dir(rot,West);
        let rot_s=mansion_rotate_dir(rot,South);let rot_n=mansion_rotate_dir(rot,North);
        match (door,dir2){
            (MansionDoorDir::Horizontal(East),South)=>{
                let p=mansion_pos_rel(pos,rot_e,1)?;
                let name=self.room_1x2_side_name(floor,is_stairs)?;
                self.add_piece(&name,p,rot,MNone)?;
            }
            (MansionDoorDir::Horizontal(East),North)=>{
                let p=mansion_pos_rel(mansion_pos_rel(pos,rot_e,1)?,rot_s,6)?;
                let name=self.room_1x2_side_name(floor,is_stairs)?;
                self.add_piece(&name,p,rot,LeftRight)?;
            }
            (MansionDoorDir::Horizontal(West),North)=>{
                let p=mansion_pos_rel(mansion_pos_rel(pos,rot_e,7)?,rot_s,6)?;
                let name=self.room_1x2_side_name(floor,is_stairs)?;
                self.add_piece(&name,p,mansion_combine_rot(rot,CW180),MNone)?;
            }
            (MansionDoorDir::Horizontal(West),South)=>{
                let p=mansion_pos_rel(pos,rot_e,7)?;
                let name=self.room_1x2_side_name(floor,is_stairs)?;
                self.add_piece(&name,p,rot,FrontBack)?;
            }
            (MansionDoorDir::Horizontal(South),East)=>{
                let p=mansion_pos_rel(pos,rot_e,1)?;
                let name=self.room_1x2_side_name(floor,is_stairs)?;
                self.add_piece(&name,p,mansion_combine_rot(rot,CW90),LeftRight)?;
            }
            (MansionDoorDir::Horizontal(South),West)=>{
                let p=mansion_pos_rel(pos,rot_e,7)?;
                let name=self.room_1x2_side_name(floor,is_stairs)?;
                self.add_piece(&name,p,mansion_combine_rot(rot,CW90),MNone)?;
            }
            (MansionDoorDir::Horizontal(North),West)=>{
                let p=mansion_pos_rel(mansion_pos_rel(pos,rot_e,7)?,rot_s,6)?;
                let name=self.room_1x2_side_name(floor,is_stairs)?;
                self.add_piece(&name,p,mansion_combine_rot(rot,CW90),FrontBack)?;
            }
            (MansionDoorDir::Horizontal(North),East)=>{
                let p=mansion_pos_rel(mansion_pos_rel(pos,rot_e,1)?,rot_s,6)?;
                let name=self.room_1x2_side_name(floor,is_stairs)?;
                self.add_piece(&name,p,mansion_combine_rot(rot,CCW90),MNone)?;
            }
            (MansionDoorDir::Horizontal(South),North)=>{
                let p=mansion_pos_rel(mansion_pos_rel(pos,rot_e,1)?,rot_n,8)?;
                let name=self.room_1x2_front_name(floor,is_stairs)?;
                self.add_piece(&name,p,rot,MNone)?;
            }
            (MansionDoorDir::Horizontal(North),South)=>{
                let p=mansion_pos_rel(mansion_pos_rel(pos,rot_e,7)?,rot_s,14)?;
                let name=self.room_1x2_front_name(floor,is_stairs)?;
                self.add_piece(&name,p,mansion_combine_rot(rot,CW180),MNone)?;
            }
            (MansionDoorDir::Horizontal(West),East)=>{
                let p=mansion_pos_rel(pos,rot_e,15)?;
                let name=self.room_1x2_front_name(floor,is_stairs)?;
                self.add_piece(&name,p,mansion_combine_rot(rot,CW90),MNone)?;
            }
            (MansionDoorDir::Horizontal(East),West)=>{
                let p=mansion_pos_rel(mansion_pos_rel(pos,rot_w,7)?,rot_s,6)?;
                let name=self.room_1x2_front_name(floor,is_stairs)?;
                self.add_piece(&name,p,mansion_combine_rot(rot,CCW90),MNone)?;
            }
            (MansionDoorDir::Up,East)=>{
                let p=mansion_pos_rel(pos,rot_e,15)?;
                let name=self.room_1x2_secret_name(floor)?;
                self.add_piece(&name,p,mansion_combine_rot(rot,CW90),MNone)?;
            }
            (MansionDoorDir::Up,South)=>{
                let p=mansion_pos_rel(pos,rot_e,1)?;
                let name=self.room_1x2_secret_name(floor)?;
                self.add_piece(&name,p,rot,MNone)?;
            }
            (MansionDoorDir::Horizontal(North),North)|(MansionDoorDir::Horizontal(South),South)
            |(MansionDoorDir::Horizontal(East),East)|(MansionDoorDir::Horizontal(West),West)
            |(MansionDoorDir::Up,North)|(MansionDoorDir::Up,West)=>{}
        }
        Ok(())
    }
    fn add_room_2x2(&mut self,pos:[i32;3],rot:BlockRotation,dir2:LargeDirection,door:LargeDirection,floor:usize)->AssetResult<()>{
        use BlockMirror::{FrontBack,LeftRight,None as MNone};
        use BlockRotation::{Clockwise90 as CW90,Clockwise180 as CW180,Counterclockwise90 as CCW90};
        use LargeDirection::{East,North,South,West};
        let(dx,dz,out_rot,mirror)=match (door,dir2){
            (East,South)=>(-7,0,rot,MNone),
            (East,North)=>(-7,6,rot,LeftRight),
            (North,East)=>(1,14,mansion_combine_rot(rot,CCW90),MNone),
            (North,West)=>(7,14,mansion_combine_rot(rot,CCW90),LeftRight),
            (South,West)=>(7,-8,mansion_combine_rot(rot,CW90),MNone),
            (South,East)=>(1,-8,mansion_combine_rot(rot,CW90),LeftRight),
            (West,North)=>(15,6,mansion_combine_rot(rot,CW180),MNone),
            (West,South)=>(15,0,rot,FrontBack),
            (North,North)|(North,South)|(South,North)|(South,South)
            |(East,East)|(East,West)|(West,East)|(West,West)=>(0,0,rot,MNone),
        };
        let p=mansion_pos_rel(mansion_pos_rel(pos,mansion_rotate_dir(rot,East),dx)?,mansion_rotate_dir(rot,South),dz)?;
        let name=self.room_2x2_name(floor)?;
        self.add_piece(&name,p,out_rot,mirror)
    }
    fn add_room_2x2_secret(&mut self,pos:[i32;3],rot:BlockRotation)->AssetResult<()>{
        let p=mansion_pos_rel(pos,mansion_rotate_dir(rot,LargeDirection::East),1)?;
        self.add_piece("2x2_s1",p,rot,BlockMirror::None)
    }
}
/// Run Mojang's `WoodlandMansionPieces::MansionPiecePlacer::createMansion`
/// across a seeded 3-floor `MansionGridTopology` starting at `start_pos`.
pub fn place_woodland_mansion(assets:&WorldgenAssets,topology:MansionGridTopology,start_pos:[i32;3])->AssetResult<LargeStructurePlacementPlan>{
    use LargeDirection::{East,North,South,West};
    let rot=topology.rotation;
    let base=topology.base_grid;
    let third=topology.third_floor_grid;
    let floors=topology.floor_rooms;
    let mut placer=MansionPlacer{assets,rng:topology.rng_after_grid,start_x:8,start_y:5,pieces:Vec::new()};
    let mut data1=MansionPlacementData{pos:start_pos,rot,wall_type:"wall_flat"};
    placer.entrance(&mut data1)?;
    let mut data2=MansionPlacementData{pos:mansion_pos_above(data1.pos,8)?,rot:data1.rot,wall_type:"wall_window"};
    let(end_x,end_y)=(8,4);
    placer.traverse_outer_walls(&mut data1,&base,South,[placer.start_x,placer.start_y],[end_x,end_y])?;
    placer.traverse_outer_walls(&mut data2,&base,South,[placer.start_x,placer.start_y],[end_x,end_y])?;
    let mut data3=MansionPlacementData{pos:mansion_pos_above(data1.pos,19)?,rot:data1.rot,wall_type:"wall_window"};
    let mut found_third=false;
    for y in 0..11{
        if found_third{break;}
        for x in (0..11).rev(){
            if found_third{break;}
            if third.house(x,y){
                data3.pos=mansion_pos_rel(data3.pos,mansion_rotate_dir(rot,South),8+(y-placer.start_y)*8)?;
                data3.pos=mansion_pos_rel(data3.pos,mansion_rotate_dir(rot,East),(x-placer.start_x)*8)?;
                placer.traverse_wall_piece(&mut data3)?;
                placer.traverse_outer_walls(&mut data3,&third,South,[x,y],[x,y])?;
                found_third=true;
            }
        }
    }
    placer.create_roof(mansion_pos_above(start_pos,16)?,rot,&base,Some(&third))?;
    placer.create_roof(mansion_pos_above(start_pos,27)?,rot,&third,None)?;
    let rot_e=mansion_rotate_dir(rot,East);let rot_w=mansion_rotate_dir(rot,West);
    let rot_s=mansion_rotate_dir(rot,South);let rot_n=mansion_rotate_dir(rot,North);
    for (floor,rooms) in floors.iter().enumerate(){
        let floor_pos=mansion_pos_above(start_pos,8*(floor as i32)+if floor==2{3}else{0})?;
        let grid=if floor==2{&third}else{&base};
        let carpet_south=if floor==0{"carpet_south_1"}else{"carpet_south_2"};
        let carpet_west=if floor==0{"carpet_west_1"}else{"carpet_west_2"};
        for y in 0..11{for x in 0..11{
            if grid.get(x,y)==1{
                let p=placer.grid_cell_pos(floor_pos,rot,x,y)?;
                placer.add_piece("corridor_floor",p,rot,BlockMirror::None)?;
                if grid.get(x,y-1)==1||(rooms.get(x,y-1)&MANSION_ROOM_LANDING)==MANSION_ROOM_LANDING{
                    placer.add_piece("carpet_north",mansion_pos_above(mansion_pos_rel(p,rot_e,1)?,1)?,rot,BlockMirror::None)?;
                }
                if grid.get(x+1,y)==1||(rooms.get(x+1,y)&MANSION_ROOM_LANDING)==MANSION_ROOM_LANDING{
                    let q=mansion_pos_above(mansion_pos_rel(mansion_pos_rel(p,rot_s,1)?,rot_e,5)?,1)?;
                    placer.add_piece("carpet_east",q,rot,BlockMirror::None)?;
                }
                if grid.get(x,y+1)==1||(rooms.get(x,y+1)&MANSION_ROOM_LANDING)==MANSION_ROOM_LANDING{
                    let q=mansion_pos_rel(mansion_pos_rel(p,rot_s,5)?,rot_w,1)?;
                    placer.add_piece(carpet_south,q,rot,BlockMirror::None)?;
                }
                if grid.get(x-1,y)==1||(rooms.get(x-1,y)&MANSION_ROOM_LANDING)==MANSION_ROOM_LANDING{
                    let q=mansion_pos_rel(mansion_pos_rel(p,rot_w,1)?,rot_n,1)?;
                    placer.add_piece(carpet_west,q,rot,BlockMirror::None)?;
                }
            }
        }}
        let wall_t=if floor==0{"indoors_wall_1"}else{"indoors_wall_2"};
        let door_t=if floor==0{"indoors_door_1"}else{"indoors_door_2"};
        let is_room_id=|gx:i32,gy:i32,rid:u32|->bool{(rooms.get(gx,gy)&MANSION_ROOM_ID_MASK)==rid};
        for y in 0..11{for x in 0..11{
            let mut is_third_landing=floor==2&&grid.get(x,y)==3;
            if grid.get(x,y)!=2&&!is_third_landing{continue;}
            let rdata=rooms.get(x,y);
            let rsize=rdata&MANSION_ROOM_SIZE_MASK;
            let rid=rdata&MANSION_ROOM_ID_MASK;
            is_third_landing=is_third_landing&&(rdata&MANSION_ROOM_LANDING)==MANSION_ROOM_LANDING;
            let mut candidates=Vec::new();
            if (rdata&MANSION_ROOM_DOOR)==MANSION_ROOM_DOOR{
                for d in [North,East,South,West]{
                    let[dx,dz]=mansion_step(d);
                    if grid.get(x+dx,y+dz)==1{candidates.push(d);}
                }
            }
            let door_dir=if !candidates.is_empty(){
                let pick=placer.rng.next_bounded(candidates.len() as u32)? as usize;
                Some(MansionDoorDir::Horizontal(candidates[pick]))
            }else if (rdata&MANSION_ROOM_ORIGIN)==MANSION_ROOM_ORIGIN{
                Some(MansionDoorDir::Up)
            }else{None};
            let room_pos=mansion_pos_rel(
                mansion_pos_rel(floor_pos,rot_s,8+(y-placer.start_y)*8)?,
                rot_e,-1+(x-placer.start_x)*8,
            )?;
            if grid.house(x-1,y)&&!is_room_id(x-1,y,rid){
                let t=if door_dir==Some(MansionDoorDir::Horizontal(West)){door_t}else{wall_t};
                placer.add_piece(t,room_pos,rot,BlockMirror::None)?;
            }
            if grid.get(x+1,y)==1&&!is_third_landing{
                let t=if door_dir==Some(MansionDoorDir::Horizontal(East)){door_t}else{wall_t};
                placer.add_piece(t,mansion_pos_rel(room_pos,rot_e,8)?,rot,BlockMirror::None)?;
            }
            if grid.house(x,y+1)&&!is_room_id(x,y+1,rid){
                let q=mansion_pos_rel(mansion_pos_rel(room_pos,rot_s,7)?,rot_e,7)?;
                let t=if door_dir==Some(MansionDoorDir::Horizontal(South)){door_t}else{wall_t};
                placer.add_piece(t,q,mansion_combine_rot(rot,BlockRotation::Clockwise90),BlockMirror::None)?;
            }
            if grid.get(x,y-1)==1&&!is_third_landing{
                let q=mansion_pos_rel(mansion_pos_rel(room_pos,rot_n,1)?,rot_e,7)?;
                let t=if door_dir==Some(MansionDoorDir::Horizontal(North)){door_t}else{wall_t};
                placer.add_piece(t,q,mansion_combine_rot(rot,BlockRotation::Clockwise90),BlockMirror::None)?;
            }
            if rsize==MANSION_ROOM_1X1{
                placer.add_room_1x1(room_pos,rot,door_dir,floor)?;
            }else if rsize==MANSION_ROOM_1X2{
                if let Some(dd)=door_dir{
                    let dir2=[North,East,South,West].into_iter().find(|&d|{
                        let[dx,dz]=mansion_step(d);is_room_id(x+dx,y+dz,rid)
                    }).ok_or_else(||fail("mansion 1x2 room missing partner cell"))?;
                    let is_stairs=(rdata&MANSION_ROOM_STAIRS)==MANSION_ROOM_STAIRS;
                    placer.add_room_1x2(room_pos,rot,dir2,dd,floor,is_stairs)?;
                }
            }else if rsize==MANSION_ROOM_2X2{
                match door_dir{
                    Some(MansionDoorDir::Horizontal(d))=>{
                        let mut dir2=mansion_clockwise(d);
                        let[dx,dz]=mansion_step(dir2);
                        if !is_room_id(x+dx,y+dz,rid){dir2=mansion_opposite(dir2);}
                        placer.add_room_2x2(room_pos,rot,dir2,d,floor)?;
                    }
                    Some(MansionDoorDir::Up)=>{placer.add_room_2x2_secret(room_pos,rot)?;}
                    None=>{}
                }
            }
        }}
    }
    LargeStructurePlacementPlan::from_selected_pieces(assets,"minecraft:mansion",placer.pieces)
}
/// Derive a complete Woodland Mansion placement plan for an eligible chunk at
/// `start_y` (`WoodlandMansionStructure::findGenerationPoint` places the root
/// at `(chunk_x * 16 + 7, start_y, chunk_z * 16 + 7)` with native seeded rotation).
pub fn generate_woodland_mansion(assets:&WorldgenAssets,world_seed:i64,chunk_x:i32,chunk_z:i32,start_y:i32)->AssetResult<LargeStructurePlacementPlan>{
    let[x,z]=root_chunk_origin(chunk_x,chunk_z)?;
    let mut probe=WorldgenRandom::legacy(0);probe.set_large_feature_seed(world_seed,chunk_x,chunk_z);
    let rotation=[BlockRotation::None,BlockRotation::Clockwise90,BlockRotation::Clockwise180,BlockRotation::Counterclockwise90][probe.next_bounded(4)? as usize];
    let topology=generate_woodland_mansion_topology(world_seed,chunk_x,chunk_z,rotation)?;
    place_woodland_mansion(assets,topology,[add(x,7)?,start_y,add(z,7)?])
}
fn mansion_step(dir:LargeDirection)->[i32;2]{
    match dir{LargeDirection::North=>[0,-1],LargeDirection::East=>[1,0],LargeDirection::South=>[0,1],LargeDirection::West=>[-1,0]}
}
fn mansion_clockwise(dir:LargeDirection)->LargeDirection{
    match dir{LargeDirection::North=>LargeDirection::East,LargeDirection::East=>LargeDirection::South,
        LargeDirection::South=>LargeDirection::West,LargeDirection::West=>LargeDirection::North}
}
fn mansion_opposite(dir:LargeDirection)->LargeDirection{mansion_clockwise(mansion_clockwise(dir))}
fn mansion_corridor(grid:&mut MansionSimpleGrid,rng:&mut LegacyWorldgenRandom,x:i32,z:i32,dir:LargeDirection,depth:u32)->AssetResult<()>{
    if depth==0{return Ok(());}
    let[dx,dz]=mansion_step(dir);
    grid.set(x,z,1);grid.set_if(x+dx,z+dz,0,1);
    for _ in 0..8{
        // Direction.from2DDataValue order differs from Plane.HORIZONTAL.
        let next=[LargeDirection::South,LargeDirection::West,LargeDirection::North,LargeDirection::East][rng.next_bounded(4)? as usize];
        if next==mansion_opposite(dir){continue;}
        if next==LargeDirection::East&&rng.next_boolean(){continue;}
        let[nx,nz]=mansion_step(next);
        if grid.get(x+dx+nx,z+dz+nz)==0&&grid.get(x+dx+2*nx,z+dz+2*nz)==0{
            mansion_corridor(grid,rng,x+dx+nx,z+dz+nz,next,depth-1)?;break;
        }
    }
    let[cx,cz]=mansion_step(mansion_clockwise(dir));
    let ax=-cx;let az=-cz;
    for (a,b) in [(cx,cz),(ax,az),(dx+cx,dz+cz),(dx+ax,dz+az),(2*dx,2*dz),(2*cx,2*cz),(2*ax,2*az)]{
        grid.set_if(x+a,z+b,0,2);
    }
    Ok(())
}
fn mansion_clean_edges(grid:&mut MansionSimpleGrid)->bool{
    let mut changed=false;
    for z in 0..11{for x in 0..11{
        if grid.get(x,z)!=0{continue;}
        let n=[(1,0),(-1,0),(0,1),(0,-1)].into_iter().filter(|&(a,b)|grid.house(x+a,z+b)).count();
        let diagonal=[(1,1),(-1,1),(1,-1),(-1,-1)].into_iter().filter(|&(a,b)|grid.house(x+a,z+b)).count();
        if n>=3||(n==2&&diagonal<=1){grid.set(x,z,2);changed=true;}
    }}
    changed
}
fn mansion_identify_rooms(grid:&MansionSimpleGrid,rooms:&mut MansionSimpleGrid,rng:&mut LegacyWorldgenRandom)->AssetResult<()>{
    let mut positions=Vec::new();
    for z in 0..11{for x in 0..11{if grid.get(x,z)==2{positions.push((x,z));}}}
    for n in (2..=positions.len()).rev(){let i=rng.next_bounded(n as u32)? as usize;positions.swap(n-1,i);}
    let mut id=10;
    for (x,z) in positions{
        if rooms.get(x,z)!=0{continue;}
        let(mut x0,mut x1,mut z0,mut z1)=(x,x,z,z);
        let free=|a,b|rooms.get(a,b)==0&&grid.get(a,b)==2;
        let size=if free(x+1,z)&&free(x,z+1)&&free(x+1,z+1){x1+=1;z1+=1;MANSION_ROOM_2X2}
        else if free(x-1,z)&&free(x,z+1)&&free(x-1,z+1){x0-=1;z1+=1;MANSION_ROOM_2X2}
        else if free(x-1,z)&&free(x,z-1)&&free(x-1,z-1){x0-=1;z0-=1;MANSION_ROOM_2X2}
        else if free(x+1,z){x1+=1;MANSION_ROOM_1X2}
        else if free(x,z+1){z1+=1;MANSION_ROOM_1X2}
        else if free(x-1,z){x0-=1;MANSION_ROOM_1X2}
        else if free(x,z-1){z0-=1;MANSION_ROOM_1X2}
        else{MANSION_ROOM_1X1};
        let mut a=if rng.next_boolean(){x0}else{x1};
        let mut b=if rng.next_boolean(){z0}else{z1};
        let mut door=MANSION_ROOM_DOOR;
        let flip=|n,lo,hi|if n==lo{hi}else{lo};
        if !grid.edges_to(a,b,1){
            a=flip(a,x0,x1);b=flip(b,z0,z1);
            if !grid.edges_to(a,b,1){
                b=flip(b,z0,z1);
                if !grid.edges_to(a,b,1){
                    a=flip(a,x0,x1);b=flip(b,z0,z1);
                    if !grid.edges_to(a,b,1){door=0;a=x0;b=z0;}
                }
            }
        }
        for j in z0..=z1{for i in x0..=x1{
            rooms.set(i,j,size|id|if i==a&&j==b{MANSION_ROOM_ORIGIN|door}else{0});
        }}
        id+=1;
    }
    Ok(())
}
fn mansion_setup_third(base:&MansionSimpleGrid,third:&mut MansionSimpleGrid,floors:&mut[MansionSimpleGrid;3],rng:&mut LegacyWorldgenRandom)->AssetResult<()>{
    let mut candidates=Vec::new();
    for z in 0..11{for x in 0..11{
        let room=floors[1].get(x,z);
        if room&MANSION_ROOM_SIZE_MASK==MANSION_ROOM_1X2&&room&MANSION_ROOM_DOOR!=0{candidates.push((x,z));}
    }}
    if candidates.is_empty(){third.rect(0,0,11,11,5);return Ok(());}
    let(x,z)=candidates[rng.next_bounded(candidates.len() as u32)? as usize];let prior=floors[1].get(x,z);
    floors[1].set(x,z,prior|MANSION_ROOM_STAIRS);
    let dirs=[LargeDirection::North,LargeDirection::East,LargeDirection::South,LargeDirection::West];
    let other=dirs.into_iter().find_map(|d|{let[a,b]=mansion_step(d);let p=(x+a,z+b);
        (floors[1].get(p.0,p.1)&MANSION_ROOM_ID_MASK==prior&MANSION_ROOM_ID_MASK).then_some(p)
    }).ok_or_else(||fail("mansion stair room has no matching 1x2 partner"))?;
    for j in 0..11{for i in 0..11{
        if !base.house(i,j){third.set(i,j,5);}
        else if (i,j)==(x,z){third.set(i,j,3);}
        else if (i,j)==other{third.set(i,j,3);floors[2].set(i,j,MANSION_ROOM_LANDING);}
    }}
    let mut directions=Vec::new();
    for d in dirs{let[a,b]=mansion_step(d);if third.get(other.0+a,other.1+b)==0{directions.push(d);}}
    if directions.is_empty(){third.rect(0,0,11,11,5);floors[1].set(x,z,prior);return Ok(());}
    let d=directions[rng.next_bounded(directions.len() as u32)? as usize];let[a,b]=mansion_step(d);
    mansion_corridor(third,rng,other.0+a,other.1+b,d,4)?;
    while mansion_clean_edges(third){}
    Ok(())
}
/// Seeded native MansionGrid: actual selected rotation draw, 11x11
/// corridor carving, edge cleaning, 1x1/1x2/2x2 pairing on all three
/// floors, optional stairs and third-floor landing. This is not the
/// MansionPiecePlacer's roof/wall/template emission program.
pub fn generate_woodland_mansion_topology(world_seed:i64,chunk_x:i32,chunk_z:i32,rotation:BlockRotation)->AssetResult<MansionGridTopology>{
    let mut rng=WorldgenRandom::legacy(0);rng.set_large_feature_seed(world_seed,chunk_x,chunk_z);
    let native=[BlockRotation::None,BlockRotation::Clockwise90,BlockRotation::Clockwise180,BlockRotation::Counterclockwise90][rng.next_bounded(4)? as usize];
    require(rotation==native,"requested mansion rotation differs from native start seed")?;
    let mut base=MansionSimpleGrid::new();
    base.rect(7,4,8,5,3);base.rect(6,4,6,5,2);base.rect(9,2,10,7,5);
    base.rect(8,2,8,3,1);base.rect(8,6,8,7,1);base.set(6,3,1);base.set(6,6,1);
    base.rect(0,0,11,1,5);base.rect(0,9,11,11,5);
    for(x,z,depth)in [(7,2,6),(7,7,6),(5,3,3),(5,6,3)]{mansion_corridor(&mut base,&mut rng,x,z,LargeDirection::West,depth)?;}
    while mansion_clean_edges(&mut base){}
    let mut floors=std::array::from_fn(|_|MansionSimpleGrid::new());
    mansion_identify_rooms(&base,&mut floors[0],&mut rng)?;mansion_identify_rooms(&base,&mut floors[1],&mut rng)?;
    floors[0].rect(8,4,8,5,MANSION_ROOM_LANDING);floors[1].rect(8,4,8,5,MANSION_ROOM_LANDING);
    let mut third=MansionSimpleGrid::new();mansion_setup_third(&base,&mut third,&mut floors,&mut rng)?;
    mansion_identify_rooms(&third,&mut floors[2],&mut rng)?;
    Ok(MansionGridTopology{rotation,base_grid:base,third_floor_grid:third,floor_rooms:floors,rng_after_grid:rng})
}

#[derive(Debug,Clone)]
enum PieceProgram{
    Fortress(FortressPiece,FortressPieceState),
    PortalRoom{spawner_placed:bool},
    StrongholdSelected(StrongholdTopologyPiece,bool),
    MineshaftRoom{kind:MineshaftType,entrances:Vec<P1Box>},
    MineshaftCorridor{kind:MineshaftType,has_rails:bool,spider_corridor:bool,spawner_placed:bool,sections:u8},
    MineshaftCrossing{kind:MineshaftType,two_floors:bool},
    MineshaftStairs(MineshaftType),
    MonumentBuilding,
    MonumentRoom(MonumentRoom),
    MonumentFitted(MonumentFittedSpec),
    MansionTemplate{template:String,transform:TemplateTransform},
}
#[derive(Debug,Clone)]
pub struct PlannedLargePiece{
    pub name:String,pub bounds:P1Box,pub depth:u32,pub orientation:Option<LargeDirection>,
    pub template_name:Option<String>,pub rotation:BlockRotation,pub mirror:BlockMirror,program:PieceProgram,
}
fn verify_size(b:P1Box,dir:LargeDirection,size:[i32;3])->AssetResult<()>{
    let min=P1Box::min(&b);let max=b.max_exclusive();let actual=std::array::from_fn::<_,3,_>(|i|i64::from(max[i])-i64::from(min[i]));
    let expected=if matches!(dir,LargeDirection::East|LargeDirection::West){[size[2],size[1],size[0]]}else{size};
    require(actual==expected.map(i64::from),"selected piece extent differs from official constructor")
}
#[derive(Debug,Clone,Copy)]
pub struct MineshaftCorridorSpec{
    pub has_rails:bool,pub spider_corridor:bool,pub spawner_placed:bool,pub sections:u8,
}
#[derive(Debug,Clone,Copy)]
pub struct LargeRasterChunk{
    pub chunk_x:i32,pub chunk_z:i32,pub min_y:i32,pub height:i32,
}
struct MineshaftBoxFill{
    chance:f32,a:[i32;3],b:[i32;3],outer:u32,inner:u32,inside_only:bool,
}
impl PlannedLargePiece{
    pub fn fortress(kind:FortressPiece,bounds:P1Box,depth:u32,orientation:LargeDirection,state:FortressPieceState)->AssetResult<Self>{
        verify_size(bounds,orientation,kind.spec().1)?;
        require(depth<=31,"fortress selected piece depth outside native limit")?;
        let valid=match kind{
            FortressPiece::BridgeEndFiller=>matches!(state,FortressPieceState::EndFiller{..}),
            FortressPiece::CastleSmallCorridorLeftTurn|FortressPiece::CastleSmallCorridorRightTurn=>matches!(state,FortressPieceState::Chest{..}),
            FortressPiece::MonsterThrone=>matches!(state,FortressPieceState::Spawner{..}),
            _=>matches!(state,FortressPieceState::Plain),
        };
        require(valid,"fortress native state does not match piece type")?;
        let(mirror,rotation)=orientation.state_transform();
        Ok(Self{name:kind.name().to_owned(),bounds,depth,orientation:Some(orientation),template_name:None,rotation,mirror,
            program:PieceProgram::Fortress(kind,state)})
    }
    pub fn portal_room(bounds:P1Box,depth:u32,orientation:LargeDirection,spawner_placed:bool)->AssetResult<Self>{
        verify_size(bounds,orientation,[11,8,16])?;
        let(mirror,rotation)=orientation.state_transform();
        Ok(Self{name:"PortalRoom".to_owned(),bounds,depth,orientation:Some(orientation),template_name:None,rotation,mirror,
            program:PieceProgram::PortalRoom{spawner_placed}})
    }
    pub fn mineshaft_room(bounds:P1Box,depth:u32,kind:MineshaftType,entrances:Vec<P1Box>)->AssetResult<Self>{
        let lo=P1Box::min(&bounds);let hi=bounds.max_exclusive();
        let ex=[i64::from(hi[0])-i64::from(lo[0]),i64::from(hi[1])-i64::from(lo[1]),i64::from(hi[2])-i64::from(lo[2])];
        require((8..=13).contains(&ex[0])&&(5..=10).contains(&ex[1])&&(8..=13).contains(&ex[2])&&depth==0,"mineshaft room extent/depth outside native bound")?;
        Ok(Self{name:"MineShaftRoom".to_owned(),bounds,depth,orientation:None,template_name:None,
            rotation:BlockRotation::None,mirror:BlockMirror::None,program:PieceProgram::MineshaftRoom{kind,entrances}})
    }
    pub fn mineshaft_corridor(bounds:P1Box,depth:u32,orientation:LargeDirection,kind:MineshaftType,
        spec:MineshaftCorridorSpec)->AssetResult<Self>{
        let MineshaftCorridorSpec{has_rails,spider_corridor,spawner_placed,sections}=spec;
        require((1..=4).contains(&sections)&&depth<=9,"mineshaft corridor sections/depth outside native bound")?;
        verify_size(bounds,orientation,[3,3,i32::from(sections)*5])?;
        let(mirror,rotation)=orientation.state_transform();
        Ok(Self{name:"MineShaftCorridor".to_owned(),bounds,depth,orientation:Some(orientation),template_name:None,rotation,mirror,
            program:PieceProgram::MineshaftCorridor{kind,has_rails,spider_corridor,spawner_placed,sections}})
    }
    pub fn mineshaft_crossing(bounds:P1Box,depth:u32,kind:MineshaftType,two_floors:bool)->AssetResult<Self>{
        let lo=P1Box::min(&bounds);let hi=bounds.max_exclusive();
        let ex=[i64::from(hi[0])-i64::from(lo[0]),i64::from(hi[1])-i64::from(lo[1]),i64::from(hi[2])-i64::from(lo[2])];
        require(ex==[5,if two_floors{7}else{3},5]&&depth<=9,"mineshaft crossing extent/depth outside native bound")?;
        Ok(Self{name:"MineShaftCrossing".to_owned(),bounds,depth,orientation:None,template_name:None,
            rotation:BlockRotation::None,mirror:BlockMirror::None,program:PieceProgram::MineshaftCrossing{kind,two_floors}})
    }
    pub fn mineshaft_stairs(bounds:P1Box,depth:u32,orientation:LargeDirection,kind:MineshaftType)->AssetResult<Self>{
        verify_size(bounds,orientation,[3,8,9])?;require(depth<=9,"mineshaft selected depth exceeds native generation bound")?;
        let(mirror,rotation)=orientation.state_transform();
        Ok(Self{name:"MineShaftStairs".to_owned(),bounds,depth,orientation:Some(orientation),template_name:None,rotation,mirror,
            program:PieceProgram::MineshaftStairs(kind)})
    }
    pub fn monument_building(bounds:P1Box,orientation:LargeDirection)->AssetResult<Self>{
        verify_size(bounds,orientation,[58,23,58])?;let(mirror,rotation)=orientation.state_transform();
        Ok(Self{name:"OceanMonumentBuilding".to_owned(),bounds,depth:0,orientation:Some(orientation),template_name:None,rotation,mirror,
            program:PieceProgram::MonumentBuilding})
    }
    pub fn monument_room(bounds:P1Box,depth:u32,orientation:LargeDirection,kind:MonumentRoom)->AssetResult<Self>{
        verify_size(bounds,orientation,kind.size())?;let(mirror,rotation)=orientation.state_transform();
        Ok(Self{name:kind.name().to_owned(),bounds,depth,orientation:Some(orientation),template_name:None,rotation,mirror,
            program:PieceProgram::MonumentRoom(kind)})
    }
    pub fn monument_fitted(bounds:P1Box,depth:u32,orientation:LargeDirection,spec:MonumentFittedSpec)->AssetResult<Self>{
        verify_size(bounds,orientation,spec.size())?;let(mirror,rotation)=orientation.state_transform();
        Ok(Self{name:spec.name().to_owned(),bounds,depth,orientation:Some(orientation),template_name:None,rotation,mirror,
            program:PieceProgram::MonumentFitted(spec)})
    }
    pub fn mansion_template(assets:&WorldgenAssets,template:&str,transform:TemplateTransform)->AssetResult<Self>{
        require(template.starts_with("minecraft:woodland_mansion/")&&transform.pivot==[0;3],"not pinned mansion piece settings")?;
        let raw=assets.templates.get(template)?;
        require(raw.palettes.len()==1&&!raw.size.contains(&0),"unexpected mansion template palette/dimensions")?;
        let bounds=transform.bounds(raw.size)?;
        Ok(Self{name:template.to_owned(),bounds,depth:0,orientation:None,template_name:Some(template.to_owned()),rotation:transform.rotation,
            mirror:transform.mirror,program:PieceProgram::MansionTemplate{template:template.to_owned(),transform}})
    }
}
#[derive(Debug)]
pub struct LargeStructurePlacementPlan{
    pub structure_id:String,pub bounding_box:P1Box,pub pieces:Vec<PlannedLargePiece>,
}
impl LargeStructurePlacementPlan{
    /// Validate caller's actual selected start pieces. The complete native
    /// selector/topology is NOT synthesized by this constructor.
    pub fn from_selected_pieces(assets:&WorldgenAssets,structure_id:&str,pieces:Vec<PlannedLargePiece>)->AssetResult<Self>{
        require(!pieces.is_empty()&&pieces.len()<=65_536,"invalid selected piece count")?;
        let def=assets.structures.get(structure_id).ok_or_else(||fail("missing official structure definition"))?;
        let mut lo=P1Box::min(&pieces[0].bounds);let mut hi=pieces[0].bounds.max_exclusive();
        for piece in &pieces{
            let expected=match piece.program{
                PieceProgram::Fortress(..)=>"minecraft:fortress",
                PieceProgram::PortalRoom{..}|PieceProgram::StrongholdSelected(..)=>"minecraft:stronghold",
                PieceProgram::MineshaftRoom{..}|PieceProgram::MineshaftCorridor{..}
                |PieceProgram::MineshaftCrossing{..}|PieceProgram::MineshaftStairs(..)=>"minecraft:mineshaft",
                PieceProgram::MonumentBuilding|PieceProgram::MonumentRoom(..)|PieceProgram::MonumentFitted(..)=>"minecraft:ocean_monument",
                PieceProgram::MansionTemplate{..}=>"minecraft:woodland_mansion",
            };
            require(def.kind==expected,"selected piece belongs to different structure family")?;
            let p=P1Box::min(&piece.bounds);let q=piece.bounds.max_exclusive();
            for i in 0..3{lo[i]=lo[i].min(p[i]);hi[i]=hi[i].max(q[i]);}
        }
        Ok(Self{structure_id:structure_id.to_owned(),bounding_box:P1Box::half_open(lo,hi)?,pieces})
    }
}
#[derive(Debug,Clone,Copy)]
pub struct LargeBlockWrite{pub local_x:u8,pub y:i32,pub local_z:u8,pub state_id:u32}
#[derive(Debug,Clone)]
pub struct LargeTerrainBlock{
    pub state_id:u32,
    /// Actual BlockState.liquid(), not merely a waterlogged state.
    pub liquid:bool,
    /// Actual BiomeManager.getBiome at requested point when required.
    pub biome:Option<String>,
    /// Actual Heightmap.Types.OCEAN_FLOOR_WG height at requested column when required.
    pub ocean_floor_wg:Option<i32>,
}
#[derive(Debug,Clone)]
pub struct LargeChestIntent{
    pub pos:[i32;3],pub loot_table:&'static str,pub loot_seed:Option<i64>,pub chest_state:Option<u32>,
    /// Native piece may clear the saved flag when a chest is attempted.
    pub clears_needed_flag:bool,
}
impl LargeChestIntent{
    /// Only a genuine newly created matching BE consumes the native draw.
    pub fn stamp_created_chest(&mut self,nbt:&mut NbtCompound,mut rng:impl FnMut()->AssetResult<i64>)->AssetResult<()>{
        require(self.loot_seed.is_none()&&nbt.get_str("id")==Some("minecraft:chest")&&
            nbt.get_int("x")==Some(self.pos[0])&&nbt.get_int("y")==Some(self.pos[1])&&nbt.get_int("z")==Some(self.pos[2]),"native chest identity")?;
        require(nbt.get("LootTable").is_none()&&nbt.get("LootTableSeed").is_none()&&
            nbt.get("Items").is_none_or(|tag|matches!(tag,NbtTag::List(items) if items.is_empty())),"native chest not empty/new")?;
        let seed=rng()?;self.loot_seed=Some(seed);
        nbt.insert("LootTable",NbtTag::String(self.loot_table.to_owned()));if seed!=0{nbt.insert("LootTableSeed",NbtTag::Long(seed));}Ok(())
    }
}
#[derive(Debug,Clone)]
pub struct LargeSpawnerIntent{pub pos:[i32;3],pub entity_id:&'static str,pub mark_attempted_before_create:bool}
#[derive(Debug,Clone)]
pub struct LargeEntityIntent{
    pub pos:[i32;3],pub entity_id:&'static str,pub persistent:bool,pub clear_marker_after_native_creation:bool,
    pub count:NativeEntityCount,pub heal_to_max:bool,
}
#[derive(Debug,Clone,Copy)]
pub enum NativeEntityCount{One,MansionAllayGroup}
impl NativeEntityCount{
    /// Resolve only in native marker order; preceding entity owner RNG
    /// consumption must precede the world-specific allay group draw.
    pub fn resolve(self,mut rng:impl FnMut(u32)->AssetResult<u32>)->AssetResult<u32>{
        match self{Self::One=>Ok(1),Self::MansionAllayGroup=>{let n=rng(3)?;require(n<3,"native allay group draw outside bound")?;Ok(1+n)}}
    }
}
#[derive(Debug,Clone)]
pub struct LargeTemplateIntent{pub template:String,pub transform:TemplateTransform,pub block_entities:Vec<([i32;3],NbtCompound)>}
#[derive(Debug,Clone,Copy)]
pub enum LargePlacementEvent{Block(usize),Chest(usize),Spawner(usize),Entity(usize),FluidTick([i32;3])}
#[derive(Debug,Default)]
pub struct ChunkLargeStructureWrites{
    pub block_writes:Vec<LargeBlockWrite>,pub chest_intents:Vec<LargeChestIntent>,pub spawner_intents:Vec<LargeSpawnerIntent>,
    pub entity_intents:Vec<LargeEntityIntent>,pub template_intents:Vec<LargeTemplateIntent>,
    pub postprocess:BTreeSet<[i32;3]>,pub events:Vec<LargePlacementEvent>,
}
#[derive(Debug,Clone,Copy)]
pub enum LargeRandomRequest{
    DecorationFloat,
    DecorationBounded(u32),
    DecorationBoolean,
    /// Historical callback request for independently saved filler streams.
    /// Autonomous projection now evaluates that stream with the shared legacy RNG.
    BridgeFillerBound{self_seed:i32,draw_index:u32,bound:u32},
}
#[derive(Debug,Clone,Copy)]
pub enum LargeRandomDraw{Float(f32),Bounded(u32),Boolean(bool)}
/// Evaluate a `LargeRandomRequest` against a `LegacyWorldgenRandom` stream.
pub fn draw_legacy_random(rng:&mut LegacyWorldgenRandom,req:LargeRandomRequest)->AssetResult<LargeRandomDraw>{
    match req{
        LargeRandomRequest::DecorationFloat=>Ok(LargeRandomDraw::Float(rng.next_float())),
        LargeRandomRequest::DecorationBounded(bound)=>Ok(LargeRandomDraw::Bounded(rng.next_bounded(bound)?)),
        LargeRandomRequest::DecorationBoolean=>Ok(LargeRandomDraw::Boolean(rng.next_boolean())),
        LargeRandomRequest::BridgeFillerBound{self_seed,draw_index,bound}=>{
            let mut local=WorldgenRandom::legacy(i64::from(self_seed));
            let mut value=local.next_bounded(bound)?;
            for _ in 0..draw_index{value=local.next_bounded(bound)?;}
            Ok(LargeRandomDraw::Bounded(value))
        }
    }
}
#[derive(Debug,Clone,Copy)]
enum CodeOp{
    Box([i32;3],[i32;3],u32,u32,bool),Set([i32;3],u32),Support([i32;3],u32),
    Smooth([i32;3],[i32;3],bool),Grates([i32;3]),EyeDraws,EyeFrame([i32;3],u32,u32,usize),FullPortal([i32;3]),
    MaybeSet([i32;3],u32,f32),MaybeBox([i32;3],[i32;3],u32,u32,f32,bool,bool),
    Chest([i32;3],&'static str),LootChest([i32;3],&'static str),Spawner([i32;3],&'static str),FluidTick([i32;3]),
    FillOnly([i32;3],[i32;3],u32),WaterBox([i32;3],[i32;3]),Elder([i32;3]),
}

// Exact MC 26.3 NetherFortressPieces source calls. Bounded constant loops
// in the 13 subclasses' postProcess methods were expanded from the local
// pinned JAR javap, including every box, fixture, support column, conditional
// native chest/spawner and entrance lava tick. Start inherits BridgeCrossing.
fn fortress_bridge_crossing(t:&BlockStateTransforms)->AssetResult<Vec<CodeOp>>{
    let air=default_state(t,"minecraft:air")?;
    let nether_bricks=default_state(t,"minecraft:nether_bricks")?;
    Ok(vec![
        CodeOp::Box([7,3,0],[11,4,18],nether_bricks,nether_bricks,false),
        CodeOp::Box([0,3,7],[18,4,11],nether_bricks,nether_bricks,false),
        CodeOp::Box([8,5,0],[10,7,18],air,air,false),
        CodeOp::Box([0,5,8],[18,7,10],air,air,false),
        CodeOp::Box([7,5,0],[7,5,7],nether_bricks,nether_bricks,false),
        CodeOp::Box([7,5,11],[7,5,18],nether_bricks,nether_bricks,false),
        CodeOp::Box([11,5,0],[11,5,7],nether_bricks,nether_bricks,false),
        CodeOp::Box([11,5,11],[11,5,18],nether_bricks,nether_bricks,false),
        CodeOp::Box([0,5,7],[7,5,7],nether_bricks,nether_bricks,false),
        CodeOp::Box([11,5,7],[18,5,7],nether_bricks,nether_bricks,false),
        CodeOp::Box([0,5,11],[7,5,11],nether_bricks,nether_bricks,false),
        CodeOp::Box([11,5,11],[18,5,11],nether_bricks,nether_bricks,false),
        CodeOp::Box([7,2,0],[11,2,5],nether_bricks,nether_bricks,false),
        CodeOp::Box([7,2,13],[11,2,18],nether_bricks,nether_bricks,false),
        CodeOp::Box([7,0,0],[11,1,3],nether_bricks,nether_bricks,false),
        CodeOp::Box([7,0,15],[11,1,18],nether_bricks,nether_bricks,false),
        CodeOp::Support([7,-1,0],nether_bricks),
        CodeOp::Support([7,-1,18],nether_bricks),
        CodeOp::Support([7,-1,1],nether_bricks),
        CodeOp::Support([7,-1,17],nether_bricks),
        CodeOp::Support([7,-1,2],nether_bricks),
        CodeOp::Support([7,-1,16],nether_bricks),
        CodeOp::Support([8,-1,0],nether_bricks),
        CodeOp::Support([8,-1,18],nether_bricks),
        CodeOp::Support([8,-1,1],nether_bricks),
        CodeOp::Support([8,-1,17],nether_bricks),
        CodeOp::Support([8,-1,2],nether_bricks),
        CodeOp::Support([8,-1,16],nether_bricks),
        CodeOp::Support([9,-1,0],nether_bricks),
        CodeOp::Support([9,-1,18],nether_bricks),
        CodeOp::Support([9,-1,1],nether_bricks),
        CodeOp::Support([9,-1,17],nether_bricks),
        CodeOp::Support([9,-1,2],nether_bricks),
        CodeOp::Support([9,-1,16],nether_bricks),
        CodeOp::Support([10,-1,0],nether_bricks),
        CodeOp::Support([10,-1,18],nether_bricks),
        CodeOp::Support([10,-1,1],nether_bricks),
        CodeOp::Support([10,-1,17],nether_bricks),
        CodeOp::Support([10,-1,2],nether_bricks),
        CodeOp::Support([10,-1,16],nether_bricks),
        CodeOp::Support([11,-1,0],nether_bricks),
        CodeOp::Support([11,-1,18],nether_bricks),
        CodeOp::Support([11,-1,1],nether_bricks),
        CodeOp::Support([11,-1,17],nether_bricks),
        CodeOp::Support([11,-1,2],nether_bricks),
        CodeOp::Support([11,-1,16],nether_bricks),
        CodeOp::Box([0,2,7],[5,2,11],nether_bricks,nether_bricks,false),
        CodeOp::Box([13,2,7],[18,2,11],nether_bricks,nether_bricks,false),
        CodeOp::Box([0,0,7],[3,1,11],nether_bricks,nether_bricks,false),
        CodeOp::Box([15,0,7],[18,1,11],nether_bricks,nether_bricks,false),
        CodeOp::Support([0,-1,7],nether_bricks),
        CodeOp::Support([18,-1,7],nether_bricks),
        CodeOp::Support([0,-1,8],nether_bricks),
        CodeOp::Support([18,-1,8],nether_bricks),
        CodeOp::Support([0,-1,9],nether_bricks),
        CodeOp::Support([18,-1,9],nether_bricks),
        CodeOp::Support([0,-1,10],nether_bricks),
        CodeOp::Support([18,-1,10],nether_bricks),
        CodeOp::Support([0,-1,11],nether_bricks),
        CodeOp::Support([18,-1,11],nether_bricks),
        CodeOp::Support([1,-1,7],nether_bricks),
        CodeOp::Support([17,-1,7],nether_bricks),
        CodeOp::Support([1,-1,8],nether_bricks),
        CodeOp::Support([17,-1,8],nether_bricks),
        CodeOp::Support([1,-1,9],nether_bricks),
        CodeOp::Support([17,-1,9],nether_bricks),
        CodeOp::Support([1,-1,10],nether_bricks),
        CodeOp::Support([17,-1,10],nether_bricks),
        CodeOp::Support([1,-1,11],nether_bricks),
        CodeOp::Support([17,-1,11],nether_bricks),
        CodeOp::Support([2,-1,7],nether_bricks),
        CodeOp::Support([16,-1,7],nether_bricks),
        CodeOp::Support([2,-1,8],nether_bricks),
        CodeOp::Support([16,-1,8],nether_bricks),
        CodeOp::Support([2,-1,9],nether_bricks),
        CodeOp::Support([16,-1,9],nether_bricks),
        CodeOp::Support([2,-1,10],nether_bricks),
        CodeOp::Support([16,-1,10],nether_bricks),
        CodeOp::Support([2,-1,11],nether_bricks),
        CodeOp::Support([16,-1,11],nether_bricks),
    ])
}
fn fortress_bridge_straight(t:&BlockStateTransforms)->AssetResult<Vec<CodeOp>>{
    let air=default_state(t,"minecraft:air")?;
    let nether_brick_fence_east_true_north_true_south_true=state(t,"minecraft:nether_brick_fence",&[("east","true"),("north","true"),("south","true")])?;
    let nether_brick_fence_north_true_south_true_west_true=state(t,"minecraft:nether_brick_fence",&[("north","true"),("south","true"),("west","true")])?;
    let nether_bricks=default_state(t,"minecraft:nether_bricks")?;
    Ok(vec![
        CodeOp::Box([0,3,0],[4,4,18],nether_bricks,nether_bricks,false),
        CodeOp::Box([1,5,0],[3,7,18],air,air,false),
        CodeOp::Box([0,5,0],[0,5,18],nether_bricks,nether_bricks,false),
        CodeOp::Box([4,5,0],[4,5,18],nether_bricks,nether_bricks,false),
        CodeOp::Box([0,2,0],[4,2,5],nether_bricks,nether_bricks,false),
        CodeOp::Box([0,2,13],[4,2,18],nether_bricks,nether_bricks,false),
        CodeOp::Box([0,0,0],[4,1,3],nether_bricks,nether_bricks,false),
        CodeOp::Box([0,0,15],[4,1,18],nether_bricks,nether_bricks,false),
        CodeOp::Support([0,-1,0],nether_bricks),
        CodeOp::Support([0,-1,18],nether_bricks),
        CodeOp::Support([0,-1,1],nether_bricks),
        CodeOp::Support([0,-1,17],nether_bricks),
        CodeOp::Support([0,-1,2],nether_bricks),
        CodeOp::Support([0,-1,16],nether_bricks),
        CodeOp::Support([1,-1,0],nether_bricks),
        CodeOp::Support([1,-1,18],nether_bricks),
        CodeOp::Support([1,-1,1],nether_bricks),
        CodeOp::Support([1,-1,17],nether_bricks),
        CodeOp::Support([1,-1,2],nether_bricks),
        CodeOp::Support([1,-1,16],nether_bricks),
        CodeOp::Support([2,-1,0],nether_bricks),
        CodeOp::Support([2,-1,18],nether_bricks),
        CodeOp::Support([2,-1,1],nether_bricks),
        CodeOp::Support([2,-1,17],nether_bricks),
        CodeOp::Support([2,-1,2],nether_bricks),
        CodeOp::Support([2,-1,16],nether_bricks),
        CodeOp::Support([3,-1,0],nether_bricks),
        CodeOp::Support([3,-1,18],nether_bricks),
        CodeOp::Support([3,-1,1],nether_bricks),
        CodeOp::Support([3,-1,17],nether_bricks),
        CodeOp::Support([3,-1,2],nether_bricks),
        CodeOp::Support([3,-1,16],nether_bricks),
        CodeOp::Support([4,-1,0],nether_bricks),
        CodeOp::Support([4,-1,18],nether_bricks),
        CodeOp::Support([4,-1,1],nether_bricks),
        CodeOp::Support([4,-1,17],nether_bricks),
        CodeOp::Support([4,-1,2],nether_bricks),
        CodeOp::Support([4,-1,16],nether_bricks),
        CodeOp::Box([0,1,1],[0,4,1],nether_brick_fence_east_true_north_true_south_true,nether_brick_fence_east_true_north_true_south_true,false),
        CodeOp::Box([0,3,4],[0,4,4],nether_brick_fence_east_true_north_true_south_true,nether_brick_fence_east_true_north_true_south_true,false),
        CodeOp::Box([0,3,14],[0,4,14],nether_brick_fence_east_true_north_true_south_true,nether_brick_fence_east_true_north_true_south_true,false),
        CodeOp::Box([0,1,17],[0,4,17],nether_brick_fence_east_true_north_true_south_true,nether_brick_fence_east_true_north_true_south_true,false),
        CodeOp::Box([4,1,1],[4,4,1],nether_brick_fence_north_true_south_true_west_true,nether_brick_fence_north_true_south_true_west_true,false),
        CodeOp::Box([4,3,4],[4,4,4],nether_brick_fence_north_true_south_true_west_true,nether_brick_fence_north_true_south_true_west_true,false),
        CodeOp::Box([4,3,14],[4,4,14],nether_brick_fence_north_true_south_true_west_true,nether_brick_fence_north_true_south_true_west_true,false),
        CodeOp::Box([4,1,17],[4,4,17],nether_brick_fence_north_true_south_true_west_true,nether_brick_fence_north_true_south_true_west_true,false),
    ])
}
fn fortress_castle_corridor_stairs(t:&BlockStateTransforms)->AssetResult<Vec<CodeOp>>{
    let air=default_state(t,"minecraft:air")?;
    let nether_brick_fence_north_true_south_true=state(t,"minecraft:nether_brick_fence",&[("north","true"),("south","true")])?;
    let nether_brick_stairs_facing_south=state(t,"minecraft:nether_brick_stairs",&[("facing","south")])?;
    let nether_bricks=default_state(t,"minecraft:nether_bricks")?;
    Ok(vec![
        CodeOp::Box([0,0,0],[4,7,0],nether_bricks,nether_bricks,false),
        CodeOp::Box([1,8,0],[3,12,0],air,air,false),
        CodeOp::Set([1,8,0],nether_brick_stairs_facing_south),
        CodeOp::Set([2,8,0],nether_brick_stairs_facing_south),
        CodeOp::Set([3,8,0],nether_brick_stairs_facing_south),
        CodeOp::Box([0,13,0],[4,13,0],nether_bricks,nether_bricks,false),
        CodeOp::Box([0,8,0],[0,12,0],nether_bricks,nether_bricks,false),
        CodeOp::Box([4,8,0],[4,12,0],nether_bricks,nether_bricks,false),
        CodeOp::Box([0,9,0],[0,10,0],nether_brick_fence_north_true_south_true,nether_brick_fence_north_true_south_true,false),
        CodeOp::Box([4,9,0],[4,10,0],nether_brick_fence_north_true_south_true,nether_brick_fence_north_true_south_true,false),
        CodeOp::Support([0,-1,0],nether_bricks),
        CodeOp::Support([1,-1,0],nether_bricks),
        CodeOp::Support([2,-1,0],nether_bricks),
        CodeOp::Support([3,-1,0],nether_bricks),
        CodeOp::Support([4,-1,0],nether_bricks),
        CodeOp::Box([0,0,1],[4,6,1],nether_bricks,nether_bricks,false),
        CodeOp::Box([1,7,1],[3,12,1],air,air,false),
        CodeOp::Set([1,7,1],nether_brick_stairs_facing_south),
        CodeOp::Set([2,7,1],nether_brick_stairs_facing_south),
        CodeOp::Set([3,7,1],nether_brick_stairs_facing_south),
        CodeOp::Box([0,13,1],[4,13,1],nether_bricks,nether_bricks,false),
        CodeOp::Box([0,7,1],[0,12,1],nether_bricks,nether_bricks,false),
        CodeOp::Box([4,7,1],[4,12,1],nether_bricks,nether_bricks,false),
        CodeOp::Support([0,-1,1],nether_bricks),
        CodeOp::Support([1,-1,1],nether_bricks),
        CodeOp::Support([2,-1,1],nether_bricks),
        CodeOp::Support([3,-1,1],nether_bricks),
        CodeOp::Support([4,-1,1],nether_bricks),
        CodeOp::Box([0,0,2],[4,5,2],nether_bricks,nether_bricks,false),
        CodeOp::Box([1,6,2],[3,11,2],air,air,false),
        CodeOp::Set([1,6,2],nether_brick_stairs_facing_south),
        CodeOp::Set([2,6,2],nether_brick_stairs_facing_south),
        CodeOp::Set([3,6,2],nether_brick_stairs_facing_south),
        CodeOp::Box([0,12,2],[4,12,2],nether_bricks,nether_bricks,false),
        CodeOp::Box([0,6,2],[0,11,2],nether_bricks,nether_bricks,false),
        CodeOp::Box([4,6,2],[4,11,2],nether_bricks,nether_bricks,false),
        CodeOp::Box([0,7,2],[0,8,2],nether_brick_fence_north_true_south_true,nether_brick_fence_north_true_south_true,false),
        CodeOp::Box([4,7,2],[4,8,2],nether_brick_fence_north_true_south_true,nether_brick_fence_north_true_south_true,false),
        CodeOp::Support([0,-1,2],nether_bricks),
        CodeOp::Support([1,-1,2],nether_bricks),
        CodeOp::Support([2,-1,2],nether_bricks),
        CodeOp::Support([3,-1,2],nether_bricks),
        CodeOp::Support([4,-1,2],nether_bricks),
        CodeOp::Box([0,0,3],[4,4,3],nether_bricks,nether_bricks,false),
        CodeOp::Box([1,5,3],[3,10,3],air,air,false),
        CodeOp::Set([1,5,3],nether_brick_stairs_facing_south),
        CodeOp::Set([2,5,3],nether_brick_stairs_facing_south),
        CodeOp::Set([3,5,3],nether_brick_stairs_facing_south),
        CodeOp::Box([0,11,3],[4,11,3],nether_bricks,nether_bricks,false),
        CodeOp::Box([0,5,3],[0,10,3],nether_bricks,nether_bricks,false),
        CodeOp::Box([4,5,3],[4,10,3],nether_bricks,nether_bricks,false),
        CodeOp::Support([0,-1,3],nether_bricks),
        CodeOp::Support([1,-1,3],nether_bricks),
        CodeOp::Support([2,-1,3],nether_bricks),
        CodeOp::Support([3,-1,3],nether_bricks),
        CodeOp::Support([4,-1,3],nether_bricks),
        CodeOp::Box([0,0,4],[4,3,4],nether_bricks,nether_bricks,false),
        CodeOp::Box([1,4,4],[3,9,4],air,air,false),
        CodeOp::Set([1,4,4],nether_brick_stairs_facing_south),
        CodeOp::Set([2,4,4],nether_brick_stairs_facing_south),
        CodeOp::Set([3,4,4],nether_brick_stairs_facing_south),
        CodeOp::Box([0,10,4],[4,10,4],nether_bricks,nether_bricks,false),
        CodeOp::Box([0,4,4],[0,9,4],nether_bricks,nether_bricks,false),
        CodeOp::Box([4,4,4],[4,9,4],nether_bricks,nether_bricks,false),
        CodeOp::Box([0,5,4],[0,6,4],nether_brick_fence_north_true_south_true,nether_brick_fence_north_true_south_true,false),
        CodeOp::Box([4,5,4],[4,6,4],nether_brick_fence_north_true_south_true,nether_brick_fence_north_true_south_true,false),
        CodeOp::Support([0,-1,4],nether_bricks),
        CodeOp::Support([1,-1,4],nether_bricks),
        CodeOp::Support([2,-1,4],nether_bricks),
        CodeOp::Support([3,-1,4],nether_bricks),
        CodeOp::Support([4,-1,4],nether_bricks),
        CodeOp::Box([0,0,5],[4,2,5],nether_bricks,nether_bricks,false),
        CodeOp::Box([1,3,5],[3,8,5],air,air,false),
        CodeOp::Set([1,3,5],nether_brick_stairs_facing_south),
        CodeOp::Set([2,3,5],nether_brick_stairs_facing_south),
        CodeOp::Set([3,3,5],nether_brick_stairs_facing_south),
        CodeOp::Box([0,9,5],[4,9,5],nether_bricks,nether_bricks,false),
        CodeOp::Box([0,3,5],[0,8,5],nether_bricks,nether_bricks,false),
        CodeOp::Box([4,3,5],[4,8,5],nether_bricks,nether_bricks,false),
        CodeOp::Support([0,-1,5],nether_bricks),
        CodeOp::Support([1,-1,5],nether_bricks),
        CodeOp::Support([2,-1,5],nether_bricks),
        CodeOp::Support([3,-1,5],nether_bricks),
        CodeOp::Support([4,-1,5],nether_bricks),
        CodeOp::Box([0,0,6],[4,1,6],nether_bricks,nether_bricks,false),
        CodeOp::Box([1,2,6],[3,7,6],air,air,false),
        CodeOp::Set([1,2,6],nether_brick_stairs_facing_south),
        CodeOp::Set([2,2,6],nether_brick_stairs_facing_south),
        CodeOp::Set([3,2,6],nether_brick_stairs_facing_south),
        CodeOp::Box([0,8,6],[4,8,6],nether_bricks,nether_bricks,false),
        CodeOp::Box([0,2,6],[0,7,6],nether_bricks,nether_bricks,false),
        CodeOp::Box([4,2,6],[4,7,6],nether_bricks,nether_bricks,false),
        CodeOp::Box([0,3,6],[0,4,6],nether_brick_fence_north_true_south_true,nether_brick_fence_north_true_south_true,false),
        CodeOp::Box([4,3,6],[4,4,6],nether_brick_fence_north_true_south_true,nether_brick_fence_north_true_south_true,false),
        CodeOp::Support([0,-1,6],nether_bricks),
        CodeOp::Support([1,-1,6],nether_bricks),
        CodeOp::Support([2,-1,6],nether_bricks),
        CodeOp::Support([3,-1,6],nether_bricks),
        CodeOp::Support([4,-1,6],nether_bricks),
        CodeOp::Box([0,0,7],[4,1,7],nether_bricks,nether_bricks,false),
        CodeOp::Box([1,2,7],[3,6,7],air,air,false),
        CodeOp::Box([0,7,7],[4,7,7],nether_bricks,nether_bricks,false),
        CodeOp::Box([0,2,7],[0,6,7],nether_bricks,nether_bricks,false),
        CodeOp::Box([4,2,7],[4,6,7],nether_bricks,nether_bricks,false),
        CodeOp::Support([0,-1,7],nether_bricks),
        CodeOp::Support([1,-1,7],nether_bricks),
        CodeOp::Support([2,-1,7],nether_bricks),
        CodeOp::Support([3,-1,7],nether_bricks),
        CodeOp::Support([4,-1,7],nether_bricks),
        CodeOp::Box([0,0,8],[4,1,8],nether_bricks,nether_bricks,false),
        CodeOp::Box([1,2,8],[3,5,8],air,air,false),
        CodeOp::Box([0,6,8],[4,6,8],nether_bricks,nether_bricks,false),
        CodeOp::Box([0,2,8],[0,5,8],nether_bricks,nether_bricks,false),
        CodeOp::Box([4,2,8],[4,5,8],nether_bricks,nether_bricks,false),
        CodeOp::Box([0,3,8],[0,4,8],nether_brick_fence_north_true_south_true,nether_brick_fence_north_true_south_true,false),
        CodeOp::Box([4,3,8],[4,4,8],nether_brick_fence_north_true_south_true,nether_brick_fence_north_true_south_true,false),
        CodeOp::Support([0,-1,8],nether_bricks),
        CodeOp::Support([1,-1,8],nether_bricks),
        CodeOp::Support([2,-1,8],nether_bricks),
        CodeOp::Support([3,-1,8],nether_bricks),
        CodeOp::Support([4,-1,8],nether_bricks),
        CodeOp::Box([0,0,9],[4,1,9],nether_bricks,nether_bricks,false),
        CodeOp::Box([1,2,9],[3,5,9],air,air,false),
        CodeOp::Box([0,6,9],[4,6,9],nether_bricks,nether_bricks,false),
        CodeOp::Box([0,2,9],[0,5,9],nether_bricks,nether_bricks,false),
        CodeOp::Box([4,2,9],[4,5,9],nether_bricks,nether_bricks,false),
        CodeOp::Support([0,-1,9],nether_bricks),
        CodeOp::Support([1,-1,9],nether_bricks),
        CodeOp::Support([2,-1,9],nether_bricks),
        CodeOp::Support([3,-1,9],nether_bricks),
        CodeOp::Support([4,-1,9],nether_bricks),
    ])
}
fn fortress_castle_corridor_t_balcony(t:&BlockStateTransforms)->AssetResult<Vec<CodeOp>>{
    let air=default_state(t,"minecraft:air")?;
    let nether_brick_fence_east_true_south_true=state(t,"minecraft:nether_brick_fence",&[("east","true"),("south","true")])?;
    let nether_brick_fence_east_true_west_true=state(t,"minecraft:nether_brick_fence",&[("east","true"),("west","true")])?;
    let nether_brick_fence_north_true_south_true=state(t,"minecraft:nether_brick_fence",&[("north","true"),("south","true")])?;
    let nether_brick_fence_south_true_west_true=state(t,"minecraft:nether_brick_fence",&[("south","true"),("west","true")])?;
    let nether_bricks=default_state(t,"minecraft:nether_bricks")?;
    Ok(vec![
        CodeOp::Box([0,0,0],[8,1,8],nether_bricks,nether_bricks,false),
        CodeOp::Box([0,2,0],[8,5,8],air,air,false),
        CodeOp::Box([0,6,0],[8,6,5],nether_bricks,nether_bricks,false),
        CodeOp::Box([0,2,0],[2,5,0],nether_bricks,nether_bricks,false),
        CodeOp::Box([6,2,0],[8,5,0],nether_bricks,nether_bricks,false),
        CodeOp::Box([1,3,0],[1,4,0],nether_brick_fence_east_true_west_true,nether_brick_fence_east_true_west_true,false),
        CodeOp::Box([7,3,0],[7,4,0],nether_brick_fence_east_true_west_true,nether_brick_fence_east_true_west_true,false),
        CodeOp::Box([0,2,4],[8,2,8],nether_bricks,nether_bricks,false),
        CodeOp::Box([1,1,4],[2,2,4],air,air,false),
        CodeOp::Box([6,1,4],[7,2,4],air,air,false),
        CodeOp::Box([1,3,8],[7,3,8],nether_brick_fence_east_true_west_true,nether_brick_fence_east_true_west_true,false),
        CodeOp::Set([0,3,8],nether_brick_fence_east_true_south_true),
        CodeOp::Set([8,3,8],nether_brick_fence_south_true_west_true),
        CodeOp::Box([0,3,6],[0,3,7],nether_brick_fence_north_true_south_true,nether_brick_fence_north_true_south_true,false),
        CodeOp::Box([8,3,6],[8,3,7],nether_brick_fence_north_true_south_true,nether_brick_fence_north_true_south_true,false),
        CodeOp::Box([0,3,4],[0,5,5],nether_bricks,nether_bricks,false),
        CodeOp::Box([8,3,4],[8,5,5],nether_bricks,nether_bricks,false),
        CodeOp::Box([1,3,5],[2,5,5],nether_bricks,nether_bricks,false),
        CodeOp::Box([6,3,5],[7,5,5],nether_bricks,nether_bricks,false),
        CodeOp::Box([1,4,5],[1,5,5],nether_brick_fence_east_true_west_true,nether_brick_fence_east_true_west_true,false),
        CodeOp::Box([7,4,5],[7,5,5],nether_brick_fence_east_true_west_true,nether_brick_fence_east_true_west_true,false),
        CodeOp::Support([0,-1,0],nether_bricks),
        CodeOp::Support([1,-1,0],nether_bricks),
        CodeOp::Support([2,-1,0],nether_bricks),
        CodeOp::Support([3,-1,0],nether_bricks),
        CodeOp::Support([4,-1,0],nether_bricks),
        CodeOp::Support([5,-1,0],nether_bricks),
        CodeOp::Support([6,-1,0],nether_bricks),
        CodeOp::Support([7,-1,0],nether_bricks),
        CodeOp::Support([8,-1,0],nether_bricks),
        CodeOp::Support([0,-1,1],nether_bricks),
        CodeOp::Support([1,-1,1],nether_bricks),
        CodeOp::Support([2,-1,1],nether_bricks),
        CodeOp::Support([3,-1,1],nether_bricks),
        CodeOp::Support([4,-1,1],nether_bricks),
        CodeOp::Support([5,-1,1],nether_bricks),
        CodeOp::Support([6,-1,1],nether_bricks),
        CodeOp::Support([7,-1,1],nether_bricks),
        CodeOp::Support([8,-1,1],nether_bricks),
        CodeOp::Support([0,-1,2],nether_bricks),
        CodeOp::Support([1,-1,2],nether_bricks),
        CodeOp::Support([2,-1,2],nether_bricks),
        CodeOp::Support([3,-1,2],nether_bricks),
        CodeOp::Support([4,-1,2],nether_bricks),
        CodeOp::Support([5,-1,2],nether_bricks),
        CodeOp::Support([6,-1,2],nether_bricks),
        CodeOp::Support([7,-1,2],nether_bricks),
        CodeOp::Support([8,-1,2],nether_bricks),
        CodeOp::Support([0,-1,3],nether_bricks),
        CodeOp::Support([1,-1,3],nether_bricks),
        CodeOp::Support([2,-1,3],nether_bricks),
        CodeOp::Support([3,-1,3],nether_bricks),
        CodeOp::Support([4,-1,3],nether_bricks),
        CodeOp::Support([5,-1,3],nether_bricks),
        CodeOp::Support([6,-1,3],nether_bricks),
        CodeOp::Support([7,-1,3],nether_bricks),
        CodeOp::Support([8,-1,3],nether_bricks),
        CodeOp::Support([0,-1,4],nether_bricks),
        CodeOp::Support([1,-1,4],nether_bricks),
        CodeOp::Support([2,-1,4],nether_bricks),
        CodeOp::Support([3,-1,4],nether_bricks),
        CodeOp::Support([4,-1,4],nether_bricks),
        CodeOp::Support([5,-1,4],nether_bricks),
        CodeOp::Support([6,-1,4],nether_bricks),
        CodeOp::Support([7,-1,4],nether_bricks),
        CodeOp::Support([8,-1,4],nether_bricks),
        CodeOp::Support([0,-1,5],nether_bricks),
        CodeOp::Support([1,-1,5],nether_bricks),
        CodeOp::Support([2,-1,5],nether_bricks),
        CodeOp::Support([3,-1,5],nether_bricks),
        CodeOp::Support([4,-1,5],nether_bricks),
        CodeOp::Support([5,-1,5],nether_bricks),
        CodeOp::Support([6,-1,5],nether_bricks),
        CodeOp::Support([7,-1,5],nether_bricks),
        CodeOp::Support([8,-1,5],nether_bricks),
    ])
}
fn fortress_castle_entrance(t:&BlockStateTransforms)->AssetResult<Vec<CodeOp>>{
    let air=default_state(t,"minecraft:air")?;
    let lava=default_state(t,"minecraft:lava")?;
    let nether_brick_fence=default_state(t,"minecraft:nether_brick_fence")?;
    let nether_brick_fence_east_true_north_true=state(t,"minecraft:nether_brick_fence",&[("east","true"),("north","true")])?;
    let nether_brick_fence_east_true_north_true_south_true=state(t,"minecraft:nether_brick_fence",&[("east","true"),("north","true"),("south","true")])?;
    let nether_brick_fence_east_true_south_true=state(t,"minecraft:nether_brick_fence",&[("east","true"),("south","true")])?;
    let nether_brick_fence_east_true_west_true=state(t,"minecraft:nether_brick_fence",&[("east","true"),("west","true")])?;
    let nether_brick_fence_north_true_south_true=state(t,"minecraft:nether_brick_fence",&[("north","true"),("south","true")])?;
    let nether_brick_fence_north_true_south_true_west_true=state(t,"minecraft:nether_brick_fence",&[("north","true"),("south","true"),("west","true")])?;
    let nether_brick_fence_north_true_west_true=state(t,"minecraft:nether_brick_fence",&[("north","true"),("west","true")])?;
    let nether_brick_fence_south_true_west_true=state(t,"minecraft:nether_brick_fence",&[("south","true"),("west","true")])?;
    let nether_bricks=default_state(t,"minecraft:nether_bricks")?;
    Ok(vec![
        CodeOp::Box([0,3,0],[12,4,12],nether_bricks,nether_bricks,false),
        CodeOp::Box([0,5,0],[12,13,12],air,air,false),
        CodeOp::Box([0,5,0],[1,12,12],nether_bricks,nether_bricks,false),
        CodeOp::Box([11,5,0],[12,12,12],nether_bricks,nether_bricks,false),
        CodeOp::Box([2,5,11],[4,12,12],nether_bricks,nether_bricks,false),
        CodeOp::Box([8,5,11],[10,12,12],nether_bricks,nether_bricks,false),
        CodeOp::Box([5,9,11],[7,12,12],nether_bricks,nether_bricks,false),
        CodeOp::Box([2,5,0],[4,12,1],nether_bricks,nether_bricks,false),
        CodeOp::Box([8,5,0],[10,12,1],nether_bricks,nether_bricks,false),
        CodeOp::Box([5,9,0],[7,12,1],nether_bricks,nether_bricks,false),
        CodeOp::Box([2,11,2],[10,12,10],nether_bricks,nether_bricks,false),
        CodeOp::Box([5,8,0],[7,8,0],nether_brick_fence,nether_brick_fence,false),
        CodeOp::Box([1,10,0],[1,11,0],nether_brick_fence_east_true_west_true,nether_brick_fence_east_true_west_true,false),
        CodeOp::Box([1,10,12],[1,11,12],nether_brick_fence_east_true_west_true,nether_brick_fence_east_true_west_true,false),
        CodeOp::Box([0,10,1],[0,11,1],nether_brick_fence_north_true_south_true,nether_brick_fence_north_true_south_true,false),
        CodeOp::Box([12,10,1],[12,11,1],nether_brick_fence_north_true_south_true,nether_brick_fence_north_true_south_true,false),
        CodeOp::Set([1,13,0],nether_bricks),
        CodeOp::Set([1,13,12],nether_bricks),
        CodeOp::Set([0,13,1],nether_bricks),
        CodeOp::Set([12,13,1],nether_bricks),
        CodeOp::Set([2,13,0],nether_brick_fence_east_true_west_true),
        CodeOp::Set([2,13,12],nether_brick_fence_east_true_west_true),
        CodeOp::Set([0,13,2],nether_brick_fence_north_true_south_true),
        CodeOp::Set([12,13,2],nether_brick_fence_north_true_south_true),
        CodeOp::Box([3,10,0],[3,11,0],nether_brick_fence_east_true_west_true,nether_brick_fence_east_true_west_true,false),
        CodeOp::Box([3,10,12],[3,11,12],nether_brick_fence_east_true_west_true,nether_brick_fence_east_true_west_true,false),
        CodeOp::Box([0,10,3],[0,11,3],nether_brick_fence_north_true_south_true,nether_brick_fence_north_true_south_true,false),
        CodeOp::Box([12,10,3],[12,11,3],nether_brick_fence_north_true_south_true,nether_brick_fence_north_true_south_true,false),
        CodeOp::Set([3,13,0],nether_bricks),
        CodeOp::Set([3,13,12],nether_bricks),
        CodeOp::Set([0,13,3],nether_bricks),
        CodeOp::Set([12,13,3],nether_bricks),
        CodeOp::Set([4,13,0],nether_brick_fence_east_true_west_true),
        CodeOp::Set([4,13,12],nether_brick_fence_east_true_west_true),
        CodeOp::Set([0,13,4],nether_brick_fence_north_true_south_true),
        CodeOp::Set([12,13,4],nether_brick_fence_north_true_south_true),
        CodeOp::Box([5,10,0],[5,11,0],nether_brick_fence_east_true_west_true,nether_brick_fence_east_true_west_true,false),
        CodeOp::Box([5,10,12],[5,11,12],nether_brick_fence_east_true_west_true,nether_brick_fence_east_true_west_true,false),
        CodeOp::Box([0,10,5],[0,11,5],nether_brick_fence_north_true_south_true,nether_brick_fence_north_true_south_true,false),
        CodeOp::Box([12,10,5],[12,11,5],nether_brick_fence_north_true_south_true,nether_brick_fence_north_true_south_true,false),
        CodeOp::Set([5,13,0],nether_bricks),
        CodeOp::Set([5,13,12],nether_bricks),
        CodeOp::Set([0,13,5],nether_bricks),
        CodeOp::Set([12,13,5],nether_bricks),
        CodeOp::Set([6,13,0],nether_brick_fence_east_true_west_true),
        CodeOp::Set([6,13,12],nether_brick_fence_east_true_west_true),
        CodeOp::Set([0,13,6],nether_brick_fence_north_true_south_true),
        CodeOp::Set([12,13,6],nether_brick_fence_north_true_south_true),
        CodeOp::Box([7,10,0],[7,11,0],nether_brick_fence_east_true_west_true,nether_brick_fence_east_true_west_true,false),
        CodeOp::Box([7,10,12],[7,11,12],nether_brick_fence_east_true_west_true,nether_brick_fence_east_true_west_true,false),
        CodeOp::Box([0,10,7],[0,11,7],nether_brick_fence_north_true_south_true,nether_brick_fence_north_true_south_true,false),
        CodeOp::Box([12,10,7],[12,11,7],nether_brick_fence_north_true_south_true,nether_brick_fence_north_true_south_true,false),
        CodeOp::Set([7,13,0],nether_bricks),
        CodeOp::Set([7,13,12],nether_bricks),
        CodeOp::Set([0,13,7],nether_bricks),
        CodeOp::Set([12,13,7],nether_bricks),
        CodeOp::Set([8,13,0],nether_brick_fence_east_true_west_true),
        CodeOp::Set([8,13,12],nether_brick_fence_east_true_west_true),
        CodeOp::Set([0,13,8],nether_brick_fence_north_true_south_true),
        CodeOp::Set([12,13,8],nether_brick_fence_north_true_south_true),
        CodeOp::Box([9,10,0],[9,11,0],nether_brick_fence_east_true_west_true,nether_brick_fence_east_true_west_true,false),
        CodeOp::Box([9,10,12],[9,11,12],nether_brick_fence_east_true_west_true,nether_brick_fence_east_true_west_true,false),
        CodeOp::Box([0,10,9],[0,11,9],nether_brick_fence_north_true_south_true,nether_brick_fence_north_true_south_true,false),
        CodeOp::Box([12,10,9],[12,11,9],nether_brick_fence_north_true_south_true,nether_brick_fence_north_true_south_true,false),
        CodeOp::Set([9,13,0],nether_bricks),
        CodeOp::Set([9,13,12],nether_bricks),
        CodeOp::Set([0,13,9],nether_bricks),
        CodeOp::Set([12,13,9],nether_bricks),
        CodeOp::Set([10,13,0],nether_brick_fence_east_true_west_true),
        CodeOp::Set([10,13,12],nether_brick_fence_east_true_west_true),
        CodeOp::Set([0,13,10],nether_brick_fence_north_true_south_true),
        CodeOp::Set([12,13,10],nether_brick_fence_north_true_south_true),
        CodeOp::Box([11,10,0],[11,11,0],nether_brick_fence_east_true_west_true,nether_brick_fence_east_true_west_true,false),
        CodeOp::Box([11,10,12],[11,11,12],nether_brick_fence_east_true_west_true,nether_brick_fence_east_true_west_true,false),
        CodeOp::Box([0,10,11],[0,11,11],nether_brick_fence_north_true_south_true,nether_brick_fence_north_true_south_true,false),
        CodeOp::Box([12,10,11],[12,11,11],nether_brick_fence_north_true_south_true,nether_brick_fence_north_true_south_true,false),
        CodeOp::Set([11,13,0],nether_bricks),
        CodeOp::Set([11,13,12],nether_bricks),
        CodeOp::Set([0,13,11],nether_bricks),
        CodeOp::Set([12,13,11],nether_bricks),
        CodeOp::Set([0,13,0],nether_brick_fence_east_true_north_true),
        CodeOp::Set([0,13,12],nether_brick_fence_east_true_south_true),
        CodeOp::Set([12,13,12],nether_brick_fence_south_true_west_true),
        CodeOp::Set([12,13,0],nether_brick_fence_north_true_west_true),
        CodeOp::Box([1,7,3],[1,8,3],nether_brick_fence_north_true_south_true_west_true,nether_brick_fence_north_true_south_true_west_true,false),
        CodeOp::Box([11,7,3],[11,8,3],nether_brick_fence_east_true_north_true_south_true,nether_brick_fence_east_true_north_true_south_true,false),
        CodeOp::Box([1,7,5],[1,8,5],nether_brick_fence_north_true_south_true_west_true,nether_brick_fence_north_true_south_true_west_true,false),
        CodeOp::Box([11,7,5],[11,8,5],nether_brick_fence_east_true_north_true_south_true,nether_brick_fence_east_true_north_true_south_true,false),
        CodeOp::Box([1,7,7],[1,8,7],nether_brick_fence_north_true_south_true_west_true,nether_brick_fence_north_true_south_true_west_true,false),
        CodeOp::Box([11,7,7],[11,8,7],nether_brick_fence_east_true_north_true_south_true,nether_brick_fence_east_true_north_true_south_true,false),
        CodeOp::Box([1,7,9],[1,8,9],nether_brick_fence_north_true_south_true_west_true,nether_brick_fence_north_true_south_true_west_true,false),
        CodeOp::Box([11,7,9],[11,8,9],nether_brick_fence_east_true_north_true_south_true,nether_brick_fence_east_true_north_true_south_true,false),
        CodeOp::Box([4,2,0],[8,2,12],nether_bricks,nether_bricks,false),
        CodeOp::Box([0,2,4],[12,2,8],nether_bricks,nether_bricks,false),
        CodeOp::Box([4,0,0],[8,1,3],nether_bricks,nether_bricks,false),
        CodeOp::Box([4,0,9],[8,1,12],nether_bricks,nether_bricks,false),
        CodeOp::Box([0,0,4],[3,1,8],nether_bricks,nether_bricks,false),
        CodeOp::Box([9,0,4],[12,1,8],nether_bricks,nether_bricks,false),
        CodeOp::Support([4,-1,0],nether_bricks),
        CodeOp::Support([4,-1,12],nether_bricks),
        CodeOp::Support([4,-1,1],nether_bricks),
        CodeOp::Support([4,-1,11],nether_bricks),
        CodeOp::Support([4,-1,2],nether_bricks),
        CodeOp::Support([4,-1,10],nether_bricks),
        CodeOp::Support([5,-1,0],nether_bricks),
        CodeOp::Support([5,-1,12],nether_bricks),
        CodeOp::Support([5,-1,1],nether_bricks),
        CodeOp::Support([5,-1,11],nether_bricks),
        CodeOp::Support([5,-1,2],nether_bricks),
        CodeOp::Support([5,-1,10],nether_bricks),
        CodeOp::Support([6,-1,0],nether_bricks),
        CodeOp::Support([6,-1,12],nether_bricks),
        CodeOp::Support([6,-1,1],nether_bricks),
        CodeOp::Support([6,-1,11],nether_bricks),
        CodeOp::Support([6,-1,2],nether_bricks),
        CodeOp::Support([6,-1,10],nether_bricks),
        CodeOp::Support([7,-1,0],nether_bricks),
        CodeOp::Support([7,-1,12],nether_bricks),
        CodeOp::Support([7,-1,1],nether_bricks),
        CodeOp::Support([7,-1,11],nether_bricks),
        CodeOp::Support([7,-1,2],nether_bricks),
        CodeOp::Support([7,-1,10],nether_bricks),
        CodeOp::Support([8,-1,0],nether_bricks),
        CodeOp::Support([8,-1,12],nether_bricks),
        CodeOp::Support([8,-1,1],nether_bricks),
        CodeOp::Support([8,-1,11],nether_bricks),
        CodeOp::Support([8,-1,2],nether_bricks),
        CodeOp::Support([8,-1,10],nether_bricks),
        CodeOp::Support([0,-1,4],nether_bricks),
        CodeOp::Support([12,-1,4],nether_bricks),
        CodeOp::Support([0,-1,5],nether_bricks),
        CodeOp::Support([12,-1,5],nether_bricks),
        CodeOp::Support([0,-1,6],nether_bricks),
        CodeOp::Support([12,-1,6],nether_bricks),
        CodeOp::Support([0,-1,7],nether_bricks),
        CodeOp::Support([12,-1,7],nether_bricks),
        CodeOp::Support([0,-1,8],nether_bricks),
        CodeOp::Support([12,-1,8],nether_bricks),
        CodeOp::Support([1,-1,4],nether_bricks),
        CodeOp::Support([11,-1,4],nether_bricks),
        CodeOp::Support([1,-1,5],nether_bricks),
        CodeOp::Support([11,-1,5],nether_bricks),
        CodeOp::Support([1,-1,6],nether_bricks),
        CodeOp::Support([11,-1,6],nether_bricks),
        CodeOp::Support([1,-1,7],nether_bricks),
        CodeOp::Support([11,-1,7],nether_bricks),
        CodeOp::Support([1,-1,8],nether_bricks),
        CodeOp::Support([11,-1,8],nether_bricks),
        CodeOp::Support([2,-1,4],nether_bricks),
        CodeOp::Support([10,-1,4],nether_bricks),
        CodeOp::Support([2,-1,5],nether_bricks),
        CodeOp::Support([10,-1,5],nether_bricks),
        CodeOp::Support([2,-1,6],nether_bricks),
        CodeOp::Support([10,-1,6],nether_bricks),
        CodeOp::Support([2,-1,7],nether_bricks),
        CodeOp::Support([10,-1,7],nether_bricks),
        CodeOp::Support([2,-1,8],nether_bricks),
        CodeOp::Support([10,-1,8],nether_bricks),
        CodeOp::Box([5,5,5],[7,5,7],nether_bricks,nether_bricks,false),
        CodeOp::Box([6,1,6],[6,4,6],air,air,false),
        CodeOp::Set([6,0,6],nether_bricks),
        CodeOp::Set([6,5,6],lava),
        CodeOp::FluidTick([6,5,6]),
    ])
}
fn fortress_castle_small_corridor_crossing(t:&BlockStateTransforms)->AssetResult<Vec<CodeOp>>{
    let air=default_state(t,"minecraft:air")?;
    let nether_bricks=default_state(t,"minecraft:nether_bricks")?;
    Ok(vec![
        CodeOp::Box([0,0,0],[4,1,4],nether_bricks,nether_bricks,false),
        CodeOp::Box([0,2,0],[4,5,4],air,air,false),
        CodeOp::Box([0,2,0],[0,5,0],nether_bricks,nether_bricks,false),
        CodeOp::Box([4,2,0],[4,5,0],nether_bricks,nether_bricks,false),
        CodeOp::Box([0,2,4],[0,5,4],nether_bricks,nether_bricks,false),
        CodeOp::Box([4,2,4],[4,5,4],nether_bricks,nether_bricks,false),
        CodeOp::Box([0,6,0],[4,6,4],nether_bricks,nether_bricks,false),
        CodeOp::Support([0,-1,0],nether_bricks),
        CodeOp::Support([0,-1,1],nether_bricks),
        CodeOp::Support([0,-1,2],nether_bricks),
        CodeOp::Support([0,-1,3],nether_bricks),
        CodeOp::Support([0,-1,4],nether_bricks),
        CodeOp::Support([1,-1,0],nether_bricks),
        CodeOp::Support([1,-1,1],nether_bricks),
        CodeOp::Support([1,-1,2],nether_bricks),
        CodeOp::Support([1,-1,3],nether_bricks),
        CodeOp::Support([1,-1,4],nether_bricks),
        CodeOp::Support([2,-1,0],nether_bricks),
        CodeOp::Support([2,-1,1],nether_bricks),
        CodeOp::Support([2,-1,2],nether_bricks),
        CodeOp::Support([2,-1,3],nether_bricks),
        CodeOp::Support([2,-1,4],nether_bricks),
        CodeOp::Support([3,-1,0],nether_bricks),
        CodeOp::Support([3,-1,1],nether_bricks),
        CodeOp::Support([3,-1,2],nether_bricks),
        CodeOp::Support([3,-1,3],nether_bricks),
        CodeOp::Support([3,-1,4],nether_bricks),
        CodeOp::Support([4,-1,0],nether_bricks),
        CodeOp::Support([4,-1,1],nether_bricks),
        CodeOp::Support([4,-1,2],nether_bricks),
        CodeOp::Support([4,-1,3],nether_bricks),
        CodeOp::Support([4,-1,4],nether_bricks),
    ])
}
fn fortress_castle_small_corridor_left_turn(t:&BlockStateTransforms)->AssetResult<Vec<CodeOp>>{
    let air=default_state(t,"minecraft:air")?;
    let nether_brick_fence_east_true_west_true=state(t,"minecraft:nether_brick_fence",&[("east","true"),("west","true")])?;
    let nether_brick_fence_north_true_south_true=state(t,"minecraft:nether_brick_fence",&[("north","true"),("south","true")])?;
    let nether_bricks=default_state(t,"minecraft:nether_bricks")?;
    Ok(vec![
        CodeOp::Box([0,0,0],[4,1,4],nether_bricks,nether_bricks,false),
        CodeOp::Box([0,2,0],[4,5,4],air,air,false),
        CodeOp::Box([4,2,0],[4,5,4],nether_bricks,nether_bricks,false),
        CodeOp::Box([4,3,1],[4,4,1],nether_brick_fence_north_true_south_true,nether_brick_fence_north_true_south_true,false),
        CodeOp::Box([4,3,3],[4,4,3],nether_brick_fence_north_true_south_true,nether_brick_fence_north_true_south_true,false),
        CodeOp::Box([0,2,0],[0,5,0],nether_bricks,nether_bricks,false),
        CodeOp::Box([0,2,4],[3,5,4],nether_bricks,nether_bricks,false),
        CodeOp::Box([1,3,4],[1,4,4],nether_brick_fence_east_true_west_true,nether_brick_fence_east_true_west_true,false),
        CodeOp::Box([3,3,4],[3,4,4],nether_brick_fence_east_true_west_true,nether_brick_fence_east_true_west_true,false),
        CodeOp::Chest([3,2,3],"minecraft:chests/nether_bridge"),
        CodeOp::Box([0,6,0],[4,6,4],nether_bricks,nether_bricks,false),
        CodeOp::Support([0,-1,0],nether_bricks),
        CodeOp::Support([0,-1,1],nether_bricks),
        CodeOp::Support([0,-1,2],nether_bricks),
        CodeOp::Support([0,-1,3],nether_bricks),
        CodeOp::Support([0,-1,4],nether_bricks),
        CodeOp::Support([1,-1,0],nether_bricks),
        CodeOp::Support([1,-1,1],nether_bricks),
        CodeOp::Support([1,-1,2],nether_bricks),
        CodeOp::Support([1,-1,3],nether_bricks),
        CodeOp::Support([1,-1,4],nether_bricks),
        CodeOp::Support([2,-1,0],nether_bricks),
        CodeOp::Support([2,-1,1],nether_bricks),
        CodeOp::Support([2,-1,2],nether_bricks),
        CodeOp::Support([2,-1,3],nether_bricks),
        CodeOp::Support([2,-1,4],nether_bricks),
        CodeOp::Support([3,-1,0],nether_bricks),
        CodeOp::Support([3,-1,1],nether_bricks),
        CodeOp::Support([3,-1,2],nether_bricks),
        CodeOp::Support([3,-1,3],nether_bricks),
        CodeOp::Support([3,-1,4],nether_bricks),
        CodeOp::Support([4,-1,0],nether_bricks),
        CodeOp::Support([4,-1,1],nether_bricks),
        CodeOp::Support([4,-1,2],nether_bricks),
        CodeOp::Support([4,-1,3],nether_bricks),
        CodeOp::Support([4,-1,4],nether_bricks),
    ])
}
fn fortress_castle_small_corridor(t:&BlockStateTransforms)->AssetResult<Vec<CodeOp>>{
    let air=default_state(t,"minecraft:air")?;
    let nether_brick_fence_north_true_south_true=state(t,"minecraft:nether_brick_fence",&[("north","true"),("south","true")])?;
    let nether_bricks=default_state(t,"minecraft:nether_bricks")?;
    Ok(vec![
        CodeOp::Box([0,0,0],[4,1,4],nether_bricks,nether_bricks,false),
        CodeOp::Box([0,2,0],[4,5,4],air,air,false),
        CodeOp::Box([0,2,0],[0,5,4],nether_bricks,nether_bricks,false),
        CodeOp::Box([4,2,0],[4,5,4],nether_bricks,nether_bricks,false),
        CodeOp::Box([0,3,1],[0,4,1],nether_brick_fence_north_true_south_true,nether_brick_fence_north_true_south_true,false),
        CodeOp::Box([0,3,3],[0,4,3],nether_brick_fence_north_true_south_true,nether_brick_fence_north_true_south_true,false),
        CodeOp::Box([4,3,1],[4,4,1],nether_brick_fence_north_true_south_true,nether_brick_fence_north_true_south_true,false),
        CodeOp::Box([4,3,3],[4,4,3],nether_brick_fence_north_true_south_true,nether_brick_fence_north_true_south_true,false),
        CodeOp::Box([0,6,0],[4,6,4],nether_bricks,nether_bricks,false),
        CodeOp::Support([0,-1,0],nether_bricks),
        CodeOp::Support([0,-1,1],nether_bricks),
        CodeOp::Support([0,-1,2],nether_bricks),
        CodeOp::Support([0,-1,3],nether_bricks),
        CodeOp::Support([0,-1,4],nether_bricks),
        CodeOp::Support([1,-1,0],nether_bricks),
        CodeOp::Support([1,-1,1],nether_bricks),
        CodeOp::Support([1,-1,2],nether_bricks),
        CodeOp::Support([1,-1,3],nether_bricks),
        CodeOp::Support([1,-1,4],nether_bricks),
        CodeOp::Support([2,-1,0],nether_bricks),
        CodeOp::Support([2,-1,1],nether_bricks),
        CodeOp::Support([2,-1,2],nether_bricks),
        CodeOp::Support([2,-1,3],nether_bricks),
        CodeOp::Support([2,-1,4],nether_bricks),
        CodeOp::Support([3,-1,0],nether_bricks),
        CodeOp::Support([3,-1,1],nether_bricks),
        CodeOp::Support([3,-1,2],nether_bricks),
        CodeOp::Support([3,-1,3],nether_bricks),
        CodeOp::Support([3,-1,4],nether_bricks),
        CodeOp::Support([4,-1,0],nether_bricks),
        CodeOp::Support([4,-1,1],nether_bricks),
        CodeOp::Support([4,-1,2],nether_bricks),
        CodeOp::Support([4,-1,3],nether_bricks),
        CodeOp::Support([4,-1,4],nether_bricks),
    ])
}
fn fortress_castle_small_corridor_right_turn(t:&BlockStateTransforms)->AssetResult<Vec<CodeOp>>{
    let air=default_state(t,"minecraft:air")?;
    let nether_brick_fence_east_true_west_true=state(t,"minecraft:nether_brick_fence",&[("east","true"),("west","true")])?;
    let nether_brick_fence_north_true_south_true=state(t,"minecraft:nether_brick_fence",&[("north","true"),("south","true")])?;
    let nether_bricks=default_state(t,"minecraft:nether_bricks")?;
    Ok(vec![
        CodeOp::Box([0,0,0],[4,1,4],nether_bricks,nether_bricks,false),
        CodeOp::Box([0,2,0],[4,5,4],air,air,false),
        CodeOp::Box([0,2,0],[0,5,4],nether_bricks,nether_bricks,false),
        CodeOp::Box([0,3,1],[0,4,1],nether_brick_fence_north_true_south_true,nether_brick_fence_north_true_south_true,false),
        CodeOp::Box([0,3,3],[0,4,3],nether_brick_fence_north_true_south_true,nether_brick_fence_north_true_south_true,false),
        CodeOp::Box([4,2,0],[4,5,0],nether_bricks,nether_bricks,false),
        CodeOp::Box([1,2,4],[4,5,4],nether_bricks,nether_bricks,false),
        CodeOp::Box([1,3,4],[1,4,4],nether_brick_fence_east_true_west_true,nether_brick_fence_east_true_west_true,false),
        CodeOp::Box([3,3,4],[3,4,4],nether_brick_fence_east_true_west_true,nether_brick_fence_east_true_west_true,false),
        CodeOp::Chest([1,2,3],"minecraft:chests/nether_bridge"),
        CodeOp::Box([0,6,0],[4,6,4],nether_bricks,nether_bricks,false),
        CodeOp::Support([0,-1,0],nether_bricks),
        CodeOp::Support([0,-1,1],nether_bricks),
        CodeOp::Support([0,-1,2],nether_bricks),
        CodeOp::Support([0,-1,3],nether_bricks),
        CodeOp::Support([0,-1,4],nether_bricks),
        CodeOp::Support([1,-1,0],nether_bricks),
        CodeOp::Support([1,-1,1],nether_bricks),
        CodeOp::Support([1,-1,2],nether_bricks),
        CodeOp::Support([1,-1,3],nether_bricks),
        CodeOp::Support([1,-1,4],nether_bricks),
        CodeOp::Support([2,-1,0],nether_bricks),
        CodeOp::Support([2,-1,1],nether_bricks),
        CodeOp::Support([2,-1,2],nether_bricks),
        CodeOp::Support([2,-1,3],nether_bricks),
        CodeOp::Support([2,-1,4],nether_bricks),
        CodeOp::Support([3,-1,0],nether_bricks),
        CodeOp::Support([3,-1,1],nether_bricks),
        CodeOp::Support([3,-1,2],nether_bricks),
        CodeOp::Support([3,-1,3],nether_bricks),
        CodeOp::Support([3,-1,4],nether_bricks),
        CodeOp::Support([4,-1,0],nether_bricks),
        CodeOp::Support([4,-1,1],nether_bricks),
        CodeOp::Support([4,-1,2],nether_bricks),
        CodeOp::Support([4,-1,3],nether_bricks),
        CodeOp::Support([4,-1,4],nether_bricks),
    ])
}
fn fortress_castle_stalk_room(t:&BlockStateTransforms)->AssetResult<Vec<CodeOp>>{
    let air=default_state(t,"minecraft:air")?;
    let nether_brick_fence_east_true_north_true=state(t,"minecraft:nether_brick_fence",&[("east","true"),("north","true")])?;
    let nether_brick_fence_east_true_north_true_south_true=state(t,"minecraft:nether_brick_fence",&[("east","true"),("north","true"),("south","true")])?;
    let nether_brick_fence_east_true_south_true=state(t,"minecraft:nether_brick_fence",&[("east","true"),("south","true")])?;
    let nether_brick_fence_east_true_west_true=state(t,"minecraft:nether_brick_fence",&[("east","true"),("west","true")])?;
    let nether_brick_fence_north_true_south_true=state(t,"minecraft:nether_brick_fence",&[("north","true"),("south","true")])?;
    let nether_brick_fence_north_true_south_true_west_true=state(t,"minecraft:nether_brick_fence",&[("north","true"),("south","true"),("west","true")])?;
    let nether_brick_fence_north_true_west_true=state(t,"minecraft:nether_brick_fence",&[("north","true"),("west","true")])?;
    let nether_brick_fence_south_true_west_true=state(t,"minecraft:nether_brick_fence",&[("south","true"),("west","true")])?;
    let nether_brick_stairs_facing_east=state(t,"minecraft:nether_brick_stairs",&[("facing","east")])?;
    let nether_brick_stairs_facing_north=state(t,"minecraft:nether_brick_stairs",&[("facing","north")])?;
    let nether_brick_stairs_facing_west=state(t,"minecraft:nether_brick_stairs",&[("facing","west")])?;
    let nether_bricks=default_state(t,"minecraft:nether_bricks")?;
    let nether_wart=default_state(t,"minecraft:nether_wart")?;
    let soul_sand=default_state(t,"minecraft:soul_sand")?;
    Ok(vec![
        CodeOp::Box([0,3,0],[12,4,12],nether_bricks,nether_bricks,false),
        CodeOp::Box([0,5,0],[12,13,12],air,air,false),
        CodeOp::Box([0,5,0],[1,12,12],nether_bricks,nether_bricks,false),
        CodeOp::Box([11,5,0],[12,12,12],nether_bricks,nether_bricks,false),
        CodeOp::Box([2,5,11],[4,12,12],nether_bricks,nether_bricks,false),
        CodeOp::Box([8,5,11],[10,12,12],nether_bricks,nether_bricks,false),
        CodeOp::Box([5,9,11],[7,12,12],nether_bricks,nether_bricks,false),
        CodeOp::Box([2,5,0],[4,12,1],nether_bricks,nether_bricks,false),
        CodeOp::Box([8,5,0],[10,12,1],nether_bricks,nether_bricks,false),
        CodeOp::Box([5,9,0],[7,12,1],nether_bricks,nether_bricks,false),
        CodeOp::Box([2,11,2],[10,12,10],nether_bricks,nether_bricks,false),
        CodeOp::Box([1,10,0],[1,11,0],nether_brick_fence_east_true_west_true,nether_brick_fence_east_true_west_true,false),
        CodeOp::Box([1,10,12],[1,11,12],nether_brick_fence_east_true_west_true,nether_brick_fence_east_true_west_true,false),
        CodeOp::Box([0,10,1],[0,11,1],nether_brick_fence_north_true_south_true,nether_brick_fence_north_true_south_true,false),
        CodeOp::Box([12,10,1],[12,11,1],nether_brick_fence_north_true_south_true,nether_brick_fence_north_true_south_true,false),
        CodeOp::Set([1,13,0],nether_bricks),
        CodeOp::Set([1,13,12],nether_bricks),
        CodeOp::Set([0,13,1],nether_bricks),
        CodeOp::Set([12,13,1],nether_bricks),
        CodeOp::Set([2,13,0],nether_brick_fence_east_true_west_true),
        CodeOp::Set([2,13,12],nether_brick_fence_east_true_west_true),
        CodeOp::Set([0,13,2],nether_brick_fence_north_true_south_true),
        CodeOp::Set([12,13,2],nether_brick_fence_north_true_south_true),
        CodeOp::Box([3,10,0],[3,11,0],nether_brick_fence_east_true_west_true,nether_brick_fence_east_true_west_true,false),
        CodeOp::Box([3,10,12],[3,11,12],nether_brick_fence_east_true_west_true,nether_brick_fence_east_true_west_true,false),
        CodeOp::Box([0,10,3],[0,11,3],nether_brick_fence_north_true_south_true,nether_brick_fence_north_true_south_true,false),
        CodeOp::Box([12,10,3],[12,11,3],nether_brick_fence_north_true_south_true,nether_brick_fence_north_true_south_true,false),
        CodeOp::Set([3,13,0],nether_bricks),
        CodeOp::Set([3,13,12],nether_bricks),
        CodeOp::Set([0,13,3],nether_bricks),
        CodeOp::Set([12,13,3],nether_bricks),
        CodeOp::Set([4,13,0],nether_brick_fence_east_true_west_true),
        CodeOp::Set([4,13,12],nether_brick_fence_east_true_west_true),
        CodeOp::Set([0,13,4],nether_brick_fence_north_true_south_true),
        CodeOp::Set([12,13,4],nether_brick_fence_north_true_south_true),
        CodeOp::Box([5,10,0],[5,11,0],nether_brick_fence_east_true_west_true,nether_brick_fence_east_true_west_true,false),
        CodeOp::Box([5,10,12],[5,11,12],nether_brick_fence_east_true_west_true,nether_brick_fence_east_true_west_true,false),
        CodeOp::Box([0,10,5],[0,11,5],nether_brick_fence_north_true_south_true,nether_brick_fence_north_true_south_true,false),
        CodeOp::Box([12,10,5],[12,11,5],nether_brick_fence_north_true_south_true,nether_brick_fence_north_true_south_true,false),
        CodeOp::Set([5,13,0],nether_bricks),
        CodeOp::Set([5,13,12],nether_bricks),
        CodeOp::Set([0,13,5],nether_bricks),
        CodeOp::Set([12,13,5],nether_bricks),
        CodeOp::Set([6,13,0],nether_brick_fence_east_true_west_true),
        CodeOp::Set([6,13,12],nether_brick_fence_east_true_west_true),
        CodeOp::Set([0,13,6],nether_brick_fence_north_true_south_true),
        CodeOp::Set([12,13,6],nether_brick_fence_north_true_south_true),
        CodeOp::Box([7,10,0],[7,11,0],nether_brick_fence_east_true_west_true,nether_brick_fence_east_true_west_true,false),
        CodeOp::Box([7,10,12],[7,11,12],nether_brick_fence_east_true_west_true,nether_brick_fence_east_true_west_true,false),
        CodeOp::Box([0,10,7],[0,11,7],nether_brick_fence_north_true_south_true,nether_brick_fence_north_true_south_true,false),
        CodeOp::Box([12,10,7],[12,11,7],nether_brick_fence_north_true_south_true,nether_brick_fence_north_true_south_true,false),
        CodeOp::Set([7,13,0],nether_bricks),
        CodeOp::Set([7,13,12],nether_bricks),
        CodeOp::Set([0,13,7],nether_bricks),
        CodeOp::Set([12,13,7],nether_bricks),
        CodeOp::Set([8,13,0],nether_brick_fence_east_true_west_true),
        CodeOp::Set([8,13,12],nether_brick_fence_east_true_west_true),
        CodeOp::Set([0,13,8],nether_brick_fence_north_true_south_true),
        CodeOp::Set([12,13,8],nether_brick_fence_north_true_south_true),
        CodeOp::Box([9,10,0],[9,11,0],nether_brick_fence_east_true_west_true,nether_brick_fence_east_true_west_true,false),
        CodeOp::Box([9,10,12],[9,11,12],nether_brick_fence_east_true_west_true,nether_brick_fence_east_true_west_true,false),
        CodeOp::Box([0,10,9],[0,11,9],nether_brick_fence_north_true_south_true,nether_brick_fence_north_true_south_true,false),
        CodeOp::Box([12,10,9],[12,11,9],nether_brick_fence_north_true_south_true,nether_brick_fence_north_true_south_true,false),
        CodeOp::Set([9,13,0],nether_bricks),
        CodeOp::Set([9,13,12],nether_bricks),
        CodeOp::Set([0,13,9],nether_bricks),
        CodeOp::Set([12,13,9],nether_bricks),
        CodeOp::Set([10,13,0],nether_brick_fence_east_true_west_true),
        CodeOp::Set([10,13,12],nether_brick_fence_east_true_west_true),
        CodeOp::Set([0,13,10],nether_brick_fence_north_true_south_true),
        CodeOp::Set([12,13,10],nether_brick_fence_north_true_south_true),
        CodeOp::Box([11,10,0],[11,11,0],nether_brick_fence_east_true_west_true,nether_brick_fence_east_true_west_true,false),
        CodeOp::Box([11,10,12],[11,11,12],nether_brick_fence_east_true_west_true,nether_brick_fence_east_true_west_true,false),
        CodeOp::Box([0,10,11],[0,11,11],nether_brick_fence_north_true_south_true,nether_brick_fence_north_true_south_true,false),
        CodeOp::Box([12,10,11],[12,11,11],nether_brick_fence_north_true_south_true,nether_brick_fence_north_true_south_true,false),
        CodeOp::Set([11,13,0],nether_bricks),
        CodeOp::Set([11,13,12],nether_bricks),
        CodeOp::Set([0,13,11],nether_bricks),
        CodeOp::Set([12,13,11],nether_bricks),
        CodeOp::Set([0,13,0],nether_brick_fence_east_true_north_true),
        CodeOp::Set([0,13,12],nether_brick_fence_east_true_south_true),
        CodeOp::Set([12,13,12],nether_brick_fence_south_true_west_true),
        CodeOp::Set([12,13,0],nether_brick_fence_north_true_west_true),
        CodeOp::Box([1,7,3],[1,8,3],nether_brick_fence_north_true_south_true_west_true,nether_brick_fence_north_true_south_true_west_true,false),
        CodeOp::Box([11,7,3],[11,8,3],nether_brick_fence_east_true_north_true_south_true,nether_brick_fence_east_true_north_true_south_true,false),
        CodeOp::Box([1,7,5],[1,8,5],nether_brick_fence_north_true_south_true_west_true,nether_brick_fence_north_true_south_true_west_true,false),
        CodeOp::Box([11,7,5],[11,8,5],nether_brick_fence_east_true_north_true_south_true,nether_brick_fence_east_true_north_true_south_true,false),
        CodeOp::Box([1,7,7],[1,8,7],nether_brick_fence_north_true_south_true_west_true,nether_brick_fence_north_true_south_true_west_true,false),
        CodeOp::Box([11,7,7],[11,8,7],nether_brick_fence_east_true_north_true_south_true,nether_brick_fence_east_true_north_true_south_true,false),
        CodeOp::Box([1,7,9],[1,8,9],nether_brick_fence_north_true_south_true_west_true,nether_brick_fence_north_true_south_true_west_true,false),
        CodeOp::Box([11,7,9],[11,8,9],nether_brick_fence_east_true_north_true_south_true,nether_brick_fence_east_true_north_true_south_true,false),
        CodeOp::Set([5,5,4],nether_brick_stairs_facing_north),
        CodeOp::Set([6,5,4],nether_brick_stairs_facing_north),
        CodeOp::Set([7,5,4],nether_brick_stairs_facing_north),
        CodeOp::Set([5,6,5],nether_brick_stairs_facing_north),
        CodeOp::Set([6,6,5],nether_brick_stairs_facing_north),
        CodeOp::Set([7,6,5],nether_brick_stairs_facing_north),
        CodeOp::Box([5,5,5],[7,5,5],nether_bricks,nether_bricks,false),
        CodeOp::Box([5,7,5],[7,10,5],air,air,false),
        CodeOp::Set([5,7,6],nether_brick_stairs_facing_north),
        CodeOp::Set([6,7,6],nether_brick_stairs_facing_north),
        CodeOp::Set([7,7,6],nether_brick_stairs_facing_north),
        CodeOp::Box([5,5,6],[7,6,6],nether_bricks,nether_bricks,false),
        CodeOp::Box([5,8,6],[7,11,6],air,air,false),
        CodeOp::Set([5,8,7],nether_brick_stairs_facing_north),
        CodeOp::Set([6,8,7],nether_brick_stairs_facing_north),
        CodeOp::Set([7,8,7],nether_brick_stairs_facing_north),
        CodeOp::Box([5,5,7],[7,7,7],nether_bricks,nether_bricks,false),
        CodeOp::Box([5,9,7],[7,12,7],air,air,false),
        CodeOp::Set([5,9,8],nether_brick_stairs_facing_north),
        CodeOp::Set([6,9,8],nether_brick_stairs_facing_north),
        CodeOp::Set([7,9,8],nether_brick_stairs_facing_north),
        CodeOp::Box([5,5,8],[7,8,8],nether_bricks,nether_bricks,false),
        CodeOp::Box([5,10,8],[7,13,8],air,air,false),
        CodeOp::Set([5,10,9],nether_brick_stairs_facing_north),
        CodeOp::Set([6,10,9],nether_brick_stairs_facing_north),
        CodeOp::Set([7,10,9],nether_brick_stairs_facing_north),
        CodeOp::Box([5,8,9],[7,9,9],nether_bricks,nether_bricks,false),
        CodeOp::Box([5,11,9],[7,14,9],air,air,false),
        CodeOp::Set([5,11,10],nether_brick_stairs_facing_north),
        CodeOp::Set([6,11,10],nether_brick_stairs_facing_north),
        CodeOp::Set([7,11,10],nether_brick_stairs_facing_north),
        CodeOp::Box([5,8,10],[7,10,10],nether_bricks,nether_bricks,false),
        CodeOp::Box([5,12,10],[7,15,10],air,air,false),
        CodeOp::Set([5,12,11],nether_brick_stairs_facing_north),
        CodeOp::Set([6,12,11],nether_brick_stairs_facing_north),
        CodeOp::Set([7,12,11],nether_brick_stairs_facing_north),
        CodeOp::Box([5,6,7],[5,7,7],nether_brick_fence_east_true_north_true_south_true,nether_brick_fence_east_true_north_true_south_true,false),
        CodeOp::Box([7,6,7],[7,7,7],nether_brick_fence_north_true_south_true_west_true,nether_brick_fence_north_true_south_true_west_true,false),
        CodeOp::Box([5,13,12],[7,13,12],air,air,false),
        CodeOp::Box([2,5,2],[3,5,3],nether_bricks,nether_bricks,false),
        CodeOp::Box([2,5,9],[3,5,10],nether_bricks,nether_bricks,false),
        CodeOp::Box([2,5,4],[2,5,8],nether_bricks,nether_bricks,false),
        CodeOp::Box([9,5,2],[10,5,3],nether_bricks,nether_bricks,false),
        CodeOp::Box([9,5,9],[10,5,10],nether_bricks,nether_bricks,false),
        CodeOp::Box([10,5,4],[10,5,8],nether_bricks,nether_bricks,false),
        CodeOp::Set([4,5,2],nether_brick_stairs_facing_west),
        CodeOp::Set([4,5,3],nether_brick_stairs_facing_west),
        CodeOp::Set([4,5,9],nether_brick_stairs_facing_west),
        CodeOp::Set([4,5,10],nether_brick_stairs_facing_west),
        CodeOp::Set([8,5,2],nether_brick_stairs_facing_east),
        CodeOp::Set([8,5,3],nether_brick_stairs_facing_east),
        CodeOp::Set([8,5,9],nether_brick_stairs_facing_east),
        CodeOp::Set([8,5,10],nether_brick_stairs_facing_east),
        CodeOp::Box([3,4,4],[4,4,8],soul_sand,soul_sand,false),
        CodeOp::Box([8,4,4],[9,4,8],soul_sand,soul_sand,false),
        CodeOp::Box([3,5,4],[4,5,8],nether_wart,nether_wart,false),
        CodeOp::Box([8,5,4],[9,5,8],nether_wart,nether_wart,false),
        CodeOp::Box([4,2,0],[8,2,12],nether_bricks,nether_bricks,false),
        CodeOp::Box([0,2,4],[12,2,8],nether_bricks,nether_bricks,false),
        CodeOp::Box([4,0,0],[8,1,3],nether_bricks,nether_bricks,false),
        CodeOp::Box([4,0,9],[8,1,12],nether_bricks,nether_bricks,false),
        CodeOp::Box([0,0,4],[3,1,8],nether_bricks,nether_bricks,false),
        CodeOp::Box([9,0,4],[12,1,8],nether_bricks,nether_bricks,false),
        CodeOp::Support([4,-1,0],nether_bricks),
        CodeOp::Support([4,-1,12],nether_bricks),
        CodeOp::Support([4,-1,1],nether_bricks),
        CodeOp::Support([4,-1,11],nether_bricks),
        CodeOp::Support([4,-1,2],nether_bricks),
        CodeOp::Support([4,-1,10],nether_bricks),
        CodeOp::Support([5,-1,0],nether_bricks),
        CodeOp::Support([5,-1,12],nether_bricks),
        CodeOp::Support([5,-1,1],nether_bricks),
        CodeOp::Support([5,-1,11],nether_bricks),
        CodeOp::Support([5,-1,2],nether_bricks),
        CodeOp::Support([5,-1,10],nether_bricks),
        CodeOp::Support([6,-1,0],nether_bricks),
        CodeOp::Support([6,-1,12],nether_bricks),
        CodeOp::Support([6,-1,1],nether_bricks),
        CodeOp::Support([6,-1,11],nether_bricks),
        CodeOp::Support([6,-1,2],nether_bricks),
        CodeOp::Support([6,-1,10],nether_bricks),
        CodeOp::Support([7,-1,0],nether_bricks),
        CodeOp::Support([7,-1,12],nether_bricks),
        CodeOp::Support([7,-1,1],nether_bricks),
        CodeOp::Support([7,-1,11],nether_bricks),
        CodeOp::Support([7,-1,2],nether_bricks),
        CodeOp::Support([7,-1,10],nether_bricks),
        CodeOp::Support([8,-1,0],nether_bricks),
        CodeOp::Support([8,-1,12],nether_bricks),
        CodeOp::Support([8,-1,1],nether_bricks),
        CodeOp::Support([8,-1,11],nether_bricks),
        CodeOp::Support([8,-1,2],nether_bricks),
        CodeOp::Support([8,-1,10],nether_bricks),
        CodeOp::Support([0,-1,4],nether_bricks),
        CodeOp::Support([12,-1,4],nether_bricks),
        CodeOp::Support([0,-1,5],nether_bricks),
        CodeOp::Support([12,-1,5],nether_bricks),
        CodeOp::Support([0,-1,6],nether_bricks),
        CodeOp::Support([12,-1,6],nether_bricks),
        CodeOp::Support([0,-1,7],nether_bricks),
        CodeOp::Support([12,-1,7],nether_bricks),
        CodeOp::Support([0,-1,8],nether_bricks),
        CodeOp::Support([12,-1,8],nether_bricks),
        CodeOp::Support([1,-1,4],nether_bricks),
        CodeOp::Support([11,-1,4],nether_bricks),
        CodeOp::Support([1,-1,5],nether_bricks),
        CodeOp::Support([11,-1,5],nether_bricks),
        CodeOp::Support([1,-1,6],nether_bricks),
        CodeOp::Support([11,-1,6],nether_bricks),
        CodeOp::Support([1,-1,7],nether_bricks),
        CodeOp::Support([11,-1,7],nether_bricks),
        CodeOp::Support([1,-1,8],nether_bricks),
        CodeOp::Support([11,-1,8],nether_bricks),
        CodeOp::Support([2,-1,4],nether_bricks),
        CodeOp::Support([10,-1,4],nether_bricks),
        CodeOp::Support([2,-1,5],nether_bricks),
        CodeOp::Support([10,-1,5],nether_bricks),
        CodeOp::Support([2,-1,6],nether_bricks),
        CodeOp::Support([10,-1,6],nether_bricks),
        CodeOp::Support([2,-1,7],nether_bricks),
        CodeOp::Support([10,-1,7],nether_bricks),
        CodeOp::Support([2,-1,8],nether_bricks),
        CodeOp::Support([10,-1,8],nether_bricks),
    ])
}
fn fortress_monster_throne(t:&BlockStateTransforms)->AssetResult<Vec<CodeOp>>{
    let air=default_state(t,"minecraft:air")?;
    let nether_brick_fence_east_true=state(t,"minecraft:nether_brick_fence",&[("east","true")])?;
    let nether_brick_fence_east_true_north_true=state(t,"minecraft:nether_brick_fence",&[("east","true"),("north","true")])?;
    let nether_brick_fence_east_true_south_true=state(t,"minecraft:nether_brick_fence",&[("east","true"),("south","true")])?;
    let nether_brick_fence_east_true_west_true=state(t,"minecraft:nether_brick_fence",&[("east","true"),("west","true")])?;
    let nether_brick_fence_north_true_south_true=state(t,"minecraft:nether_brick_fence",&[("north","true"),("south","true")])?;
    let nether_brick_fence_north_true_west_true=state(t,"minecraft:nether_brick_fence",&[("north","true"),("west","true")])?;
    let nether_brick_fence_south_true_west_true=state(t,"minecraft:nether_brick_fence",&[("south","true"),("west","true")])?;
    let nether_brick_fence_west_true=state(t,"minecraft:nether_brick_fence",&[("west","true")])?;
    let nether_bricks=default_state(t,"minecraft:nether_bricks")?;
    Ok(vec![
        CodeOp::Box([0,2,0],[6,7,7],air,air,false),
        CodeOp::Box([1,0,0],[5,1,7],nether_bricks,nether_bricks,false),
        CodeOp::Box([1,2,1],[5,2,7],nether_bricks,nether_bricks,false),
        CodeOp::Box([1,3,2],[5,3,7],nether_bricks,nether_bricks,false),
        CodeOp::Box([1,4,3],[5,4,7],nether_bricks,nether_bricks,false),
        CodeOp::Box([1,2,0],[1,4,2],nether_bricks,nether_bricks,false),
        CodeOp::Box([5,2,0],[5,4,2],nether_bricks,nether_bricks,false),
        CodeOp::Box([1,5,2],[1,5,3],nether_bricks,nether_bricks,false),
        CodeOp::Box([5,5,2],[5,5,3],nether_bricks,nether_bricks,false),
        CodeOp::Box([0,5,3],[0,5,8],nether_bricks,nether_bricks,false),
        CodeOp::Box([6,5,3],[6,5,8],nether_bricks,nether_bricks,false),
        CodeOp::Box([1,5,8],[5,5,8],nether_bricks,nether_bricks,false),
        CodeOp::Set([1,6,3],nether_brick_fence_west_true),
        CodeOp::Set([5,6,3],nether_brick_fence_east_true),
        CodeOp::Set([0,6,3],nether_brick_fence_east_true_north_true),
        CodeOp::Set([6,6,3],nether_brick_fence_north_true_west_true),
        CodeOp::Box([0,6,4],[0,6,7],nether_brick_fence_north_true_south_true,nether_brick_fence_north_true_south_true,false),
        CodeOp::Box([6,6,4],[6,6,7],nether_brick_fence_north_true_south_true,nether_brick_fence_north_true_south_true,false),
        CodeOp::Set([0,6,8],nether_brick_fence_east_true_south_true),
        CodeOp::Set([6,6,8],nether_brick_fence_south_true_west_true),
        CodeOp::Box([1,6,8],[5,6,8],nether_brick_fence_east_true_west_true,nether_brick_fence_east_true_west_true,false),
        CodeOp::Set([1,7,8],nether_brick_fence_east_true),
        CodeOp::Box([2,7,8],[4,7,8],nether_brick_fence_east_true_west_true,nether_brick_fence_east_true_west_true,false),
        CodeOp::Set([5,7,8],nether_brick_fence_west_true),
        CodeOp::Set([2,8,8],nether_brick_fence_east_true),
        CodeOp::Set([3,8,8],nether_brick_fence_east_true_west_true),
        CodeOp::Set([4,8,8],nether_brick_fence_west_true),
        CodeOp::Spawner([3,5,5],"minecraft:blaze"),
        CodeOp::Support([0,-1,0],nether_bricks),
        CodeOp::Support([0,-1,1],nether_bricks),
        CodeOp::Support([0,-1,2],nether_bricks),
        CodeOp::Support([0,-1,3],nether_bricks),
        CodeOp::Support([0,-1,4],nether_bricks),
        CodeOp::Support([0,-1,5],nether_bricks),
        CodeOp::Support([0,-1,6],nether_bricks),
        CodeOp::Support([1,-1,0],nether_bricks),
        CodeOp::Support([1,-1,1],nether_bricks),
        CodeOp::Support([1,-1,2],nether_bricks),
        CodeOp::Support([1,-1,3],nether_bricks),
        CodeOp::Support([1,-1,4],nether_bricks),
        CodeOp::Support([1,-1,5],nether_bricks),
        CodeOp::Support([1,-1,6],nether_bricks),
        CodeOp::Support([2,-1,0],nether_bricks),
        CodeOp::Support([2,-1,1],nether_bricks),
        CodeOp::Support([2,-1,2],nether_bricks),
        CodeOp::Support([2,-1,3],nether_bricks),
        CodeOp::Support([2,-1,4],nether_bricks),
        CodeOp::Support([2,-1,5],nether_bricks),
        CodeOp::Support([2,-1,6],nether_bricks),
        CodeOp::Support([3,-1,0],nether_bricks),
        CodeOp::Support([3,-1,1],nether_bricks),
        CodeOp::Support([3,-1,2],nether_bricks),
        CodeOp::Support([3,-1,3],nether_bricks),
        CodeOp::Support([3,-1,4],nether_bricks),
        CodeOp::Support([3,-1,5],nether_bricks),
        CodeOp::Support([3,-1,6],nether_bricks),
        CodeOp::Support([4,-1,0],nether_bricks),
        CodeOp::Support([4,-1,1],nether_bricks),
        CodeOp::Support([4,-1,2],nether_bricks),
        CodeOp::Support([4,-1,3],nether_bricks),
        CodeOp::Support([4,-1,4],nether_bricks),
        CodeOp::Support([4,-1,5],nether_bricks),
        CodeOp::Support([4,-1,6],nether_bricks),
        CodeOp::Support([5,-1,0],nether_bricks),
        CodeOp::Support([5,-1,1],nether_bricks),
        CodeOp::Support([5,-1,2],nether_bricks),
        CodeOp::Support([5,-1,3],nether_bricks),
        CodeOp::Support([5,-1,4],nether_bricks),
        CodeOp::Support([5,-1,5],nether_bricks),
        CodeOp::Support([5,-1,6],nether_bricks),
        CodeOp::Support([6,-1,0],nether_bricks),
        CodeOp::Support([6,-1,1],nether_bricks),
        CodeOp::Support([6,-1,2],nether_bricks),
        CodeOp::Support([6,-1,3],nether_bricks),
        CodeOp::Support([6,-1,4],nether_bricks),
        CodeOp::Support([6,-1,5],nether_bricks),
        CodeOp::Support([6,-1,6],nether_bricks),
    ])
}
fn fortress_room_crossing(t:&BlockStateTransforms)->AssetResult<Vec<CodeOp>>{
    let air=default_state(t,"minecraft:air")?;
    let nether_brick_fence_east_true_west_true=state(t,"minecraft:nether_brick_fence",&[("east","true"),("west","true")])?;
    let nether_brick_fence_north_true_south_true=state(t,"minecraft:nether_brick_fence",&[("north","true"),("south","true")])?;
    let nether_bricks=default_state(t,"minecraft:nether_bricks")?;
    Ok(vec![
        CodeOp::Box([0,0,0],[6,1,6],nether_bricks,nether_bricks,false),
        CodeOp::Box([0,2,0],[6,7,6],air,air,false),
        CodeOp::Box([0,2,0],[1,6,0],nether_bricks,nether_bricks,false),
        CodeOp::Box([0,2,6],[1,6,6],nether_bricks,nether_bricks,false),
        CodeOp::Box([5,2,0],[6,6,0],nether_bricks,nether_bricks,false),
        CodeOp::Box([5,2,6],[6,6,6],nether_bricks,nether_bricks,false),
        CodeOp::Box([0,2,0],[0,6,1],nether_bricks,nether_bricks,false),
        CodeOp::Box([0,2,5],[0,6,6],nether_bricks,nether_bricks,false),
        CodeOp::Box([6,2,0],[6,6,1],nether_bricks,nether_bricks,false),
        CodeOp::Box([6,2,5],[6,6,6],nether_bricks,nether_bricks,false),
        CodeOp::Box([2,6,0],[4,6,0],nether_bricks,nether_bricks,false),
        CodeOp::Box([2,5,0],[4,5,0],nether_brick_fence_east_true_west_true,nether_brick_fence_east_true_west_true,false),
        CodeOp::Box([2,6,6],[4,6,6],nether_bricks,nether_bricks,false),
        CodeOp::Box([2,5,6],[4,5,6],nether_brick_fence_east_true_west_true,nether_brick_fence_east_true_west_true,false),
        CodeOp::Box([0,6,2],[0,6,4],nether_bricks,nether_bricks,false),
        CodeOp::Box([0,5,2],[0,5,4],nether_brick_fence_north_true_south_true,nether_brick_fence_north_true_south_true,false),
        CodeOp::Box([6,6,2],[6,6,4],nether_bricks,nether_bricks,false),
        CodeOp::Box([6,5,2],[6,5,4],nether_brick_fence_north_true_south_true,nether_brick_fence_north_true_south_true,false),
        CodeOp::Support([0,-1,0],nether_bricks),
        CodeOp::Support([0,-1,1],nether_bricks),
        CodeOp::Support([0,-1,2],nether_bricks),
        CodeOp::Support([0,-1,3],nether_bricks),
        CodeOp::Support([0,-1,4],nether_bricks),
        CodeOp::Support([0,-1,5],nether_bricks),
        CodeOp::Support([0,-1,6],nether_bricks),
        CodeOp::Support([1,-1,0],nether_bricks),
        CodeOp::Support([1,-1,1],nether_bricks),
        CodeOp::Support([1,-1,2],nether_bricks),
        CodeOp::Support([1,-1,3],nether_bricks),
        CodeOp::Support([1,-1,4],nether_bricks),
        CodeOp::Support([1,-1,5],nether_bricks),
        CodeOp::Support([1,-1,6],nether_bricks),
        CodeOp::Support([2,-1,0],nether_bricks),
        CodeOp::Support([2,-1,1],nether_bricks),
        CodeOp::Support([2,-1,2],nether_bricks),
        CodeOp::Support([2,-1,3],nether_bricks),
        CodeOp::Support([2,-1,4],nether_bricks),
        CodeOp::Support([2,-1,5],nether_bricks),
        CodeOp::Support([2,-1,6],nether_bricks),
        CodeOp::Support([3,-1,0],nether_bricks),
        CodeOp::Support([3,-1,1],nether_bricks),
        CodeOp::Support([3,-1,2],nether_bricks),
        CodeOp::Support([3,-1,3],nether_bricks),
        CodeOp::Support([3,-1,4],nether_bricks),
        CodeOp::Support([3,-1,5],nether_bricks),
        CodeOp::Support([3,-1,6],nether_bricks),
        CodeOp::Support([4,-1,0],nether_bricks),
        CodeOp::Support([4,-1,1],nether_bricks),
        CodeOp::Support([4,-1,2],nether_bricks),
        CodeOp::Support([4,-1,3],nether_bricks),
        CodeOp::Support([4,-1,4],nether_bricks),
        CodeOp::Support([4,-1,5],nether_bricks),
        CodeOp::Support([4,-1,6],nether_bricks),
        CodeOp::Support([5,-1,0],nether_bricks),
        CodeOp::Support([5,-1,1],nether_bricks),
        CodeOp::Support([5,-1,2],nether_bricks),
        CodeOp::Support([5,-1,3],nether_bricks),
        CodeOp::Support([5,-1,4],nether_bricks),
        CodeOp::Support([5,-1,5],nether_bricks),
        CodeOp::Support([5,-1,6],nether_bricks),
        CodeOp::Support([6,-1,0],nether_bricks),
        CodeOp::Support([6,-1,1],nether_bricks),
        CodeOp::Support([6,-1,2],nether_bricks),
        CodeOp::Support([6,-1,3],nether_bricks),
        CodeOp::Support([6,-1,4],nether_bricks),
        CodeOp::Support([6,-1,5],nether_bricks),
        CodeOp::Support([6,-1,6],nether_bricks),
    ])
}
fn fortress_stairs_room(t:&BlockStateTransforms)->AssetResult<Vec<CodeOp>>{
    let air=default_state(t,"minecraft:air")?;
    let nether_brick_fence_east_true_west_true=state(t,"minecraft:nether_brick_fence",&[("east","true"),("west","true")])?;
    let nether_brick_fence_north_true_south_true=state(t,"minecraft:nether_brick_fence",&[("north","true"),("south","true")])?;
    let nether_bricks=default_state(t,"minecraft:nether_bricks")?;
    Ok(vec![
        CodeOp::Box([0,0,0],[6,1,6],nether_bricks,nether_bricks,false),
        CodeOp::Box([0,2,0],[6,10,6],air,air,false),
        CodeOp::Box([0,2,0],[1,8,0],nether_bricks,nether_bricks,false),
        CodeOp::Box([5,2,0],[6,8,0],nether_bricks,nether_bricks,false),
        CodeOp::Box([0,2,1],[0,8,6],nether_bricks,nether_bricks,false),
        CodeOp::Box([6,2,1],[6,8,6],nether_bricks,nether_bricks,false),
        CodeOp::Box([1,2,6],[5,8,6],nether_bricks,nether_bricks,false),
        CodeOp::Box([0,3,2],[0,5,4],nether_brick_fence_north_true_south_true,nether_brick_fence_north_true_south_true,false),
        CodeOp::Box([6,3,2],[6,5,2],nether_brick_fence_north_true_south_true,nether_brick_fence_north_true_south_true,false),
        CodeOp::Box([6,3,4],[6,5,4],nether_brick_fence_north_true_south_true,nether_brick_fence_north_true_south_true,false),
        CodeOp::Set([5,2,5],nether_bricks),
        CodeOp::Box([4,2,5],[4,3,5],nether_bricks,nether_bricks,false),
        CodeOp::Box([3,2,5],[3,4,5],nether_bricks,nether_bricks,false),
        CodeOp::Box([2,2,5],[2,5,5],nether_bricks,nether_bricks,false),
        CodeOp::Box([1,2,5],[1,6,5],nether_bricks,nether_bricks,false),
        CodeOp::Box([1,7,1],[5,7,4],nether_bricks,nether_bricks,false),
        CodeOp::Box([6,8,2],[6,8,4],air,air,false),
        CodeOp::Box([2,6,0],[4,8,0],nether_bricks,nether_bricks,false),
        CodeOp::Box([2,5,0],[4,5,0],nether_brick_fence_east_true_west_true,nether_brick_fence_east_true_west_true,false),
        CodeOp::Support([0,-1,0],nether_bricks),
        CodeOp::Support([0,-1,1],nether_bricks),
        CodeOp::Support([0,-1,2],nether_bricks),
        CodeOp::Support([0,-1,3],nether_bricks),
        CodeOp::Support([0,-1,4],nether_bricks),
        CodeOp::Support([0,-1,5],nether_bricks),
        CodeOp::Support([0,-1,6],nether_bricks),
        CodeOp::Support([1,-1,0],nether_bricks),
        CodeOp::Support([1,-1,1],nether_bricks),
        CodeOp::Support([1,-1,2],nether_bricks),
        CodeOp::Support([1,-1,3],nether_bricks),
        CodeOp::Support([1,-1,4],nether_bricks),
        CodeOp::Support([1,-1,5],nether_bricks),
        CodeOp::Support([1,-1,6],nether_bricks),
        CodeOp::Support([2,-1,0],nether_bricks),
        CodeOp::Support([2,-1,1],nether_bricks),
        CodeOp::Support([2,-1,2],nether_bricks),
        CodeOp::Support([2,-1,3],nether_bricks),
        CodeOp::Support([2,-1,4],nether_bricks),
        CodeOp::Support([2,-1,5],nether_bricks),
        CodeOp::Support([2,-1,6],nether_bricks),
        CodeOp::Support([3,-1,0],nether_bricks),
        CodeOp::Support([3,-1,1],nether_bricks),
        CodeOp::Support([3,-1,2],nether_bricks),
        CodeOp::Support([3,-1,3],nether_bricks),
        CodeOp::Support([3,-1,4],nether_bricks),
        CodeOp::Support([3,-1,5],nether_bricks),
        CodeOp::Support([3,-1,6],nether_bricks),
        CodeOp::Support([4,-1,0],nether_bricks),
        CodeOp::Support([4,-1,1],nether_bricks),
        CodeOp::Support([4,-1,2],nether_bricks),
        CodeOp::Support([4,-1,3],nether_bricks),
        CodeOp::Support([4,-1,4],nether_bricks),
        CodeOp::Support([4,-1,5],nether_bricks),
        CodeOp::Support([4,-1,6],nether_bricks),
        CodeOp::Support([5,-1,0],nether_bricks),
        CodeOp::Support([5,-1,1],nether_bricks),
        CodeOp::Support([5,-1,2],nether_bricks),
        CodeOp::Support([5,-1,3],nether_bricks),
        CodeOp::Support([5,-1,4],nether_bricks),
        CodeOp::Support([5,-1,5],nether_bricks),
        CodeOp::Support([5,-1,6],nether_bricks),
        CodeOp::Support([6,-1,0],nether_bricks),
        CodeOp::Support([6,-1,1],nether_bricks),
        CodeOp::Support([6,-1,2],nether_bricks),
        CodeOp::Support([6,-1,3],nether_bricks),
        CodeOp::Support([6,-1,4],nether_bricks),
        CodeOp::Support([6,-1,5],nether_bricks),
        CodeOp::Support([6,-1,6],nether_bricks),
    ])
}

// Exact PortalRoom: 12 native nextFloat > 0.9 eye trials before all
// frame writes, then conditional nine portal blocks; spawner is separate.
fn stronghold_portal_geometry(t:&BlockStateTransforms)->AssetResult<Vec<CodeOp>>{
    let end_portal_frame_eye_false_facing_east=state(t,"minecraft:end_portal_frame",&[("eye","false"),("facing","east")])?;
    let end_portal_frame_eye_false_facing_north=state(t,"minecraft:end_portal_frame",&[("eye","false"),("facing","north")])?;
    let end_portal_frame_eye_false_facing_south=state(t,"minecraft:end_portal_frame",&[("eye","false"),("facing","south")])?;
    let end_portal_frame_eye_false_facing_west=state(t,"minecraft:end_portal_frame",&[("eye","false"),("facing","west")])?;
    let end_portal_frame_eye_true_facing_east=state(t,"minecraft:end_portal_frame",&[("eye","true"),("facing","east")])?;
    let end_portal_frame_eye_true_facing_north=state(t,"minecraft:end_portal_frame",&[("eye","true"),("facing","north")])?;
    let end_portal_frame_eye_true_facing_south=state(t,"minecraft:end_portal_frame",&[("eye","true"),("facing","south")])?;
    let end_portal_frame_eye_true_facing_west=state(t,"minecraft:end_portal_frame",&[("eye","true"),("facing","west")])?;
    let iron_bars_east_true_west_true=state(t,"minecraft:iron_bars",&[("east","true"),("west","true")])?;
    let iron_bars_north_true_south_true=state(t,"minecraft:iron_bars",&[("north","true"),("south","true")])?;
    let lava=default_state(t,"minecraft:lava")?;
    let stone_brick_stairs_facing_north=state(t,"minecraft:stone_brick_stairs",&[("facing","north")])?;
    Ok(vec![
        CodeOp::Smooth([0,0,0],[10,7,15],false),
        CodeOp::Grates([4,1,0]),
        CodeOp::Smooth([1,6,1],[1,6,14],false),
        CodeOp::Smooth([9,6,1],[9,6,14],false),
        CodeOp::Smooth([2,6,1],[8,6,2],false),
        CodeOp::Smooth([2,6,14],[8,6,14],false),
        CodeOp::Smooth([1,1,1],[2,1,4],false),
        CodeOp::Smooth([8,1,1],[9,1,4],false),
        CodeOp::Box([1,1,1],[1,1,3],lava,lava,false),
        CodeOp::Box([9,1,1],[9,1,3],lava,lava,false),
        CodeOp::Smooth([3,1,8],[7,1,12],false),
        CodeOp::Box([4,1,9],[6,1,11],lava,lava,false),
        CodeOp::Box([0,3,3],[0,4,3],iron_bars_north_true_south_true,iron_bars_north_true_south_true,false),
        CodeOp::Box([10,3,3],[10,4,3],iron_bars_north_true_south_true,iron_bars_north_true_south_true,false),
        CodeOp::Box([0,3,5],[0,4,5],iron_bars_north_true_south_true,iron_bars_north_true_south_true,false),
        CodeOp::Box([10,3,5],[10,4,5],iron_bars_north_true_south_true,iron_bars_north_true_south_true,false),
        CodeOp::Box([0,3,7],[0,4,7],iron_bars_north_true_south_true,iron_bars_north_true_south_true,false),
        CodeOp::Box([10,3,7],[10,4,7],iron_bars_north_true_south_true,iron_bars_north_true_south_true,false),
        CodeOp::Box([0,3,9],[0,4,9],iron_bars_north_true_south_true,iron_bars_north_true_south_true,false),
        CodeOp::Box([10,3,9],[10,4,9],iron_bars_north_true_south_true,iron_bars_north_true_south_true,false),
        CodeOp::Box([0,3,11],[0,4,11],iron_bars_north_true_south_true,iron_bars_north_true_south_true,false),
        CodeOp::Box([10,3,11],[10,4,11],iron_bars_north_true_south_true,iron_bars_north_true_south_true,false),
        CodeOp::Box([0,3,13],[0,4,13],iron_bars_north_true_south_true,iron_bars_north_true_south_true,false),
        CodeOp::Box([10,3,13],[10,4,13],iron_bars_north_true_south_true,iron_bars_north_true_south_true,false),
        CodeOp::Box([2,3,15],[2,4,15],iron_bars_east_true_west_true,iron_bars_east_true_west_true,false),
        CodeOp::Box([4,3,15],[4,4,15],iron_bars_east_true_west_true,iron_bars_east_true_west_true,false),
        CodeOp::Box([6,3,15],[6,4,15],iron_bars_east_true_west_true,iron_bars_east_true_west_true,false),
        CodeOp::Box([8,3,15],[8,4,15],iron_bars_east_true_west_true,iron_bars_east_true_west_true,false),
        CodeOp::Smooth([4,1,5],[6,1,7],false),
        CodeOp::Smooth([4,2,6],[6,2,7],false),
        CodeOp::Smooth([4,3,7],[6,3,7],false),
        CodeOp::Set([4,1,4],stone_brick_stairs_facing_north),
        CodeOp::Set([4,2,5],stone_brick_stairs_facing_north),
        CodeOp::Set([4,3,6],stone_brick_stairs_facing_north),
        CodeOp::Set([5,1,4],stone_brick_stairs_facing_north),
        CodeOp::Set([5,2,5],stone_brick_stairs_facing_north),
        CodeOp::Set([5,3,6],stone_brick_stairs_facing_north),
        CodeOp::Set([6,1,4],stone_brick_stairs_facing_north),
        CodeOp::Set([6,2,5],stone_brick_stairs_facing_north),
        CodeOp::Set([6,3,6],stone_brick_stairs_facing_north),
        CodeOp::EyeDraws,
        CodeOp::EyeFrame([4,3,8],end_portal_frame_eye_false_facing_north,end_portal_frame_eye_true_facing_north,0),
        CodeOp::EyeFrame([5,3,8],end_portal_frame_eye_false_facing_north,end_portal_frame_eye_true_facing_north,1),
        CodeOp::EyeFrame([6,3,8],end_portal_frame_eye_false_facing_north,end_portal_frame_eye_true_facing_north,2),
        CodeOp::EyeFrame([4,3,12],end_portal_frame_eye_false_facing_south,end_portal_frame_eye_true_facing_south,3),
        CodeOp::EyeFrame([5,3,12],end_portal_frame_eye_false_facing_south,end_portal_frame_eye_true_facing_south,4),
        CodeOp::EyeFrame([6,3,12],end_portal_frame_eye_false_facing_south,end_portal_frame_eye_true_facing_south,5),
        CodeOp::EyeFrame([3,3,9],end_portal_frame_eye_false_facing_east,end_portal_frame_eye_true_facing_east,6),
        CodeOp::EyeFrame([3,3,10],end_portal_frame_eye_false_facing_east,end_portal_frame_eye_true_facing_east,7),
        CodeOp::EyeFrame([3,3,11],end_portal_frame_eye_false_facing_east,end_portal_frame_eye_true_facing_east,8),
        CodeOp::EyeFrame([7,3,9],end_portal_frame_eye_false_facing_west,end_portal_frame_eye_true_facing_west,9),
        CodeOp::EyeFrame([7,3,10],end_portal_frame_eye_false_facing_west,end_portal_frame_eye_true_facing_west,10),
        CodeOp::EyeFrame([7,3,11],end_portal_frame_eye_false_facing_west,end_portal_frame_eye_true_facing_west,11),
        CodeOp::FullPortal([4,3,9]),
        CodeOp::FullPortal([5,3,9]),
        CodeOp::FullPortal([6,3,9]),
        CodeOp::FullPortal([4,3,10]),
        CodeOp::FullPortal([5,3,10]),
        CodeOp::FullPortal([6,3,10]),
        CodeOp::FullPortal([4,3,11]),
        CodeOp::FullPortal([5,3,11]),
        CodeOp::FullPortal([6,3,11]),
        CodeOp::Spawner([5,3,6],"minecraft:silverfish"),
    ])
}


fn next_float(random:&mut impl FnMut(LargeRandomRequest)->AssetResult<LargeRandomDraw>)->AssetResult<f32>{
    let LargeRandomDraw::Float(v)=random(LargeRandomRequest::DecorationFloat)? else{return Err(fail("native decoration RNG type mismatch"));};
    require(v.is_finite()&&(0.0..1.0).contains(&v),"native decoration RNG float bounds")?;Ok(v)
}
fn next_bounded(random:&mut impl FnMut(LargeRandomRequest)->AssetResult<LargeRandomDraw>,bound:u32)->AssetResult<u32>{
    require(bound>0,"native decoration RNG bound must be positive")?;
    let LargeRandomDraw::Bounded(v)=random(LargeRandomRequest::DecorationBounded(bound))? else{return Err(fail("native decoration RNG bounded type mismatch"));};
    require(v<bound,"native decoration RNG bounded draw out of range")?;Ok(v)
}
fn next_boolean(random:&mut impl FnMut(LargeRandomRequest)->AssetResult<LargeRandomDraw>)->AssetResult<bool>{
    let LargeRandomDraw::Boolean(v)=random(LargeRandomRequest::DecorationBoolean)? else{return Err(fail("native decoration RNG boolean type mismatch"));};
    Ok(v)
}
fn fortress_filler(t:&BlockStateTransforms,seed:i32)->AssetResult<Vec<CodeOp>>{
    let brick=default_state(t,"minecraft:nether_bricks")?;
    let mut random=WorldgenRandom::legacy(i64::from(seed));
    let mut end=|bound:u32|->AssetResult<i32>{Ok(random.next_bounded(bound)? as i32)};
    let mut ops=Vec::new();
    // BridgeEndFiller.postProcess creates a legacy random using its saved
    // selfSeed, then these 27 draws, including every out-of-clip column.
    for x in 0..=4{for y in 3..=4{ops.push(CodeOp::Box([x,y,0],[x,y,end(8)?],brick,brick,false));}}
    for x in [0,4]{ops.push(CodeOp::Box([x,5,0],[x,5,end(8)?],brick,brick,false));}
    for x in 0..=4{ops.push(CodeOp::Box([x,2,0],[x,2,end(5)?],brick,brick,false));}
    for x in 0..=4{for y in 0..=1{ops.push(CodeOp::Box([x,y,0],[x,y,end(3)?],brick,brick,false));}}
    Ok(ops)
}
fn fortress_geometry(kind:FortressPiece,flags:FortressPieceState,t:&BlockStateTransforms)->AssetResult<Vec<CodeOp>>{
    match kind{
        FortressPiece::Start|FortressPiece::BridgeCrossing=>fortress_bridge_crossing(t),
        FortressPiece::BridgeStraight=>fortress_bridge_straight(t),
        FortressPiece::BridgeEndFiller=>{
            let FortressPieceState::EndFiller{self_seed}=flags else{return Err(fail("saved filler seed required"));};
            fortress_filler(t,self_seed)
        }
        FortressPiece::CastleEntrance=>fortress_castle_entrance(t),
        FortressPiece::CastleSmallCorridor=>fortress_castle_small_corridor(t),
        FortressPiece::CastleSmallCorridorLeftTurn=>fortress_castle_small_corridor_left_turn(t),
        FortressPiece::CastleSmallCorridorRightTurn=>fortress_castle_small_corridor_right_turn(t),
        FortressPiece::CastleStalkRoom=>fortress_castle_stalk_room(t),
        FortressPiece::MonsterThrone=>fortress_monster_throne(t),
        FortressPiece::StairsRoom=>fortress_stairs_room(t),
        FortressPiece::CastleCorridorTBalcony=>fortress_castle_corridor_t_balcony(t),
        FortressPiece::CastleCorridorStairs=>fortress_castle_corridor_stairs(t),
        FortressPiece::CastleSmallCorridorCrossing=>fortress_castle_small_corridor_crossing(t),
        FortressPiece::RoomCrossing=>fortress_room_crossing(t),
    }
}
// StrongholdPiece.generateSmallDoor exact frame/door/pressure-button
// order. Opening and Grates are the same native branch used by PortalRoom.
fn stronghold_small_door(t:&BlockStateTransforms,ops:&mut Vec<CodeOp>,door:StrongholdDoor,origin:[i32;3])->AssetResult<()>{
    match door{
        StrongholdDoor::Opening=>{
            let air=default_state(t,"minecraft:cave_air")?;
            ops.push(CodeOp::Box(origin,offset(origin,[2,2,0])?,air,air,false));
        }
        StrongholdDoor::Grates=>ops.push(CodeOp::Grates(origin)),
        StrongholdDoor::Wood|StrongholdDoor::Iron=>{
            let brick=default_state(t,"minecraft:stone_bricks")?;
            for local in [[0,0,0],[0,1,0],[0,2,0],[1,2,0],[2,2,0],[2,1,0],[2,0,0]]{
                ops.push(CodeOp::Set(offset(origin,local)?,brick));
            }
            let block=if door==StrongholdDoor::Wood{"minecraft:oak_door"}else{"minecraft:iron_door"};
            ops.push(CodeOp::Set(offset(origin,[1,0,0])?,default_state(t,block)?));
            ops.push(CodeOp::Set(offset(origin,[1,1,0])?,state(t,block,&[("half","upper")])?));
            if door==StrongholdDoor::Iron{
                ops.push(CodeOp::Set(offset(origin,[2,1,1])?,state(t,"minecraft:stone_button",&[("facing","north")])?));
                ops.push(CodeOp::Set(offset(origin,[2,1,-1])?,state(t,"minecraft:stone_button",&[("facing","south")])?));
            }
        }
    }
    Ok(())
}
fn stronghold_selected_geometry(t:&BlockStateTransforms,p:StrongholdTopologyPiece)->AssetResult<Vec<CodeOp>>{
    use StrongholdPieceKind as K;
    let brick=default_state(t,"minecraft:stone_bricks")?;let air=default_state(t,"minecraft:cave_air")?;
    let mut ops=Vec::new();
    match (p.kind,p.fields){
        (K::Start|K::StairsDown,StrongholdPieceFields::Plain)=>{
            ops.push(CodeOp::Smooth([0,0,0],[4,10,4],true));
            stronghold_small_door(t,&mut ops,p.door,[1,7,0])?;
            stronghold_small_door(t,&mut ops,StrongholdDoor::Opening,[1,1,4])?;
            let slab=default_state(t,"minecraft:smooth_stone_slab")?;
            for(pos,id) in [([2,6,1],brick),([1,5,1],brick),([1,6,1],slab),([1,5,2],brick),
                ([1,4,3],brick),([1,5,3],slab),([2,4,3],brick),([3,3,3],brick),([3,4,3],slab),
                ([3,3,2],brick),([3,2,1],brick),([3,3,1],slab),([2,2,1],brick),
                ([1,1,1],brick),([1,2,1],slab),([1,1,2],brick),([1,1,3],slab)]{
                ops.push(CodeOp::Set(pos,id));
            }
        }
        (K::StraightStairsDown,StrongholdPieceFields::Plain)=>{
            ops.push(CodeOp::Smooth([0,0,0],[4,10,7],true));
            stronghold_small_door(t,&mut ops,p.door,[1,7,0])?;
            stronghold_small_door(t,&mut ops,StrongholdDoor::Opening,[1,1,7])?;
            let stairs=state(t,"minecraft:cobblestone_stairs",&[("facing","south")])?;
            for i in 0..6{
                for x in 1..=3{ops.push(CodeOp::Set([x,6-i,1+i],stairs));}
                if i<5{for x in 1..=3{ops.push(CodeOp::Set([x,5-i,1+i],brick));}}
            }
        }
        (K::LeftTurn|K::RightTurn,StrongholdPieceFields::Plain)=>{
            ops.push(CodeOp::Smooth([0,0,0],[4,4,4],true));
            stronghold_small_door(t,&mut ops,p.door,[1,1,0])?;
            let left=matches!(p.orientation,LargeDirection::North|LargeDirection::East)==(p.kind==K::LeftTurn);
            let x=if left{0}else{4};
            ops.push(CodeOp::Box([x,1,1],[x,3,3],air,air,false));
        }
        (K::Straight,StrongholdPieceFields::Straight{left,right})=>{
            ops.push(CodeOp::Smooth([0,0,0],[4,4,6],true));
            stronghold_small_door(t,&mut ops,p.door,[1,1,0])?;
            stronghold_small_door(t,&mut ops,StrongholdDoor::Opening,[1,1,6])?;
            let east=state(t,"minecraft:wall_torch",&[("facing","east")])?;
            let west=state(t,"minecraft:wall_torch",&[("facing","west")])?;
            for(pos,id) in [([1,2,1],east),([3,2,1],west),([1,2,5],east),([3,2,5],west)]{ops.push(CodeOp::MaybeSet(pos,id,0.1));}
            if left{ops.push(CodeOp::Box([0,1,2],[0,3,4],air,air,false));}
            if right{ops.push(CodeOp::Box([4,1,2],[4,3,4],air,air,false));}
        }
        (K::ChestCorridor,StrongholdPieceFields::ChestCorridor{placed})=>{
            ops.push(CodeOp::Smooth([0,0,0],[4,4,6],true));
            stronghold_small_door(t,&mut ops,p.door,[1,1,0])?;
            stronghold_small_door(t,&mut ops,StrongholdDoor::Opening,[1,1,6])?;
            ops.push(CodeOp::Box([3,1,2],[3,1,4],brick,brick,false));
            let slab=default_state(t,"minecraft:stone_brick_slab")?;
            for pos in [[3,1,1],[3,1,5],[3,2,2],[3,2,4]]{ops.push(CodeOp::Set(pos,slab));}
            for z in 2..=4{ops.push(CodeOp::Set([2,1,z],slab));}
            if !placed{ops.push(CodeOp::Chest([3,2,3],"minecraft:chests/stronghold_corridor"));}
        }
        (K::PrisonHall,StrongholdPieceFields::Plain)=>{
            ops.push(CodeOp::Smooth([0,0,0],[8,4,10],true));
            stronghold_small_door(t,&mut ops,p.door,[1,1,0])?;
            ops.push(CodeOp::Box([1,1,10],[3,3,10],air,air,false));
            for z in [1,3,7,9]{ops.push(CodeOp::Smooth([4,1,z],[4,3,z],false));}
            let ns=state(t,"minecraft:iron_bars",&[("north","true"),("south","true")])?;
            let nse=state(t,"minecraft:iron_bars",&[("north","true"),("south","true"),("east","true")])?;
            let we=state(t,"minecraft:iron_bars",&[("west","true"),("east","true")])?;
            for y in 1..=3{
                for(pos,id) in [([4,y,4],ns),([4,y,5],nse),([4,y,6],ns),([5,y,5],we),([6,y,5],we),([7,y,5],we)]{ops.push(CodeOp::Set(pos,id));}
            }
            for z in [2,8]{ops.push(CodeOp::Set([4,3,z],ns));}
            let lower=state(t,"minecraft:iron_door",&[("facing","west")])?;
            let upper=state(t,"minecraft:iron_door",&[("facing","west"),("half","upper")])?;
            for z in [2,8]{ops.push(CodeOp::Set([4,1,z],lower));ops.push(CodeOp::Set([4,2,z],upper));}
        }
        (K::FiveCrossing,StrongholdPieceFields::FiveCrossing{left_low,left_high,right_low,right_high})=>{
            ops.push(CodeOp::Smooth([0,0,0],[9,8,10],true));
            stronghold_small_door(t,&mut ops,p.door,[4,3,0])?;
            for (open,a,b) in [(left_low,[0,3,1],[0,5,3]),(right_low,[9,3,1],[9,5,3]),
                (left_high,[0,5,7],[0,7,9]),(right_high,[9,5,7],[9,7,9]),(true,[5,1,10],[7,3,10])]{
                if open{ops.push(CodeOp::Box(a,b,air,air,false));}
            }
            for(a,b)in [([1,2,1],[8,2,6]),([4,1,5],[4,4,9]),([8,1,5],[8,4,9]),([1,4,7],[3,4,9]),([1,3,5],[3,3,6])]{ops.push(CodeOp::Smooth(a,b,false));}
            let slab=default_state(t,"minecraft:smooth_stone_slab")?;
            for(a,b)in [([1,3,4],[3,3,4]),([1,4,6],[3,4,6])]{ops.push(CodeOp::Box(a,b,slab,slab,false));}
            ops.push(CodeOp::Smooth([5,1,7],[7,1,8],false));
            for(a,b)in [([5,1,9],[7,1,9]),([5,2,7],[7,2,7]),([4,5,7],[4,5,9]),([8,5,7],[8,5,9])]{ops.push(CodeOp::Box(a,b,slab,slab,false));}
            let double=state(t,"minecraft:smooth_stone_slab",&[("type","double")])?;
            ops.push(CodeOp::Box([5,5,7],[7,5,9],double,double,false));
            ops.push(CodeOp::Set([6,5,6],state(t,"minecraft:wall_torch",&[("facing","south")])?));
        }
        (K::RoomCrossing,StrongholdPieceFields::RoomCrossing{variant})=>{
            ops.push(CodeOp::Smooth([0,0,0],[10,6,10],true));
            stronghold_small_door(t,&mut ops,p.door,[4,1,0])?;
            for(a,b)in [([4,1,10],[6,3,10]),([0,1,4],[0,3,6]),([10,1,4],[10,3,6])]{ops.push(CodeOp::Box(a,b,air,air,false));}
            match variant{
                0=>{
                    for y in 1..=3{ops.push(CodeOp::Set([5,y,5],brick));}
                    // Bytecode uses south at z=4 and north at z=6.
                    for(pos,facing)in [([4,3,5],"west"),([6,3,5],"east"),([5,3,4],"south"),([5,3,6],"north")]{
                        ops.push(CodeOp::Set(pos,state(t,"minecraft:wall_torch",&[("facing",facing)])?));
                    }
                    let slab=default_state(t,"minecraft:smooth_stone_slab")?;
                    for pos in [[4,1,4],[4,1,5],[4,1,6],[6,1,4],[6,1,5],[6,1,6],[5,1,4],[5,1,6]]{ops.push(CodeOp::Set(pos,slab));}
                }
                1=>{
                    for i in 0..5{for pos in [[3,1,3+i],[7,1,3+i],[3+i,1,3],[3+i,1,7]]{ops.push(CodeOp::Set(pos,brick));}}
                    for y in 1..=3{ops.push(CodeOp::Set([5,y,5],brick));}
                    ops.push(CodeOp::Set([5,4,5],default_state(t,"minecraft:water")?));
                }
                2=>{
                    let cobble=default_state(t,"minecraft:cobblestone")?;let planks=default_state(t,"minecraft:oak_planks")?;
                    for z in 1..=9{for pos in [[1,3,z],[9,3,z]]{ops.push(CodeOp::Set(pos,cobble));}}
                    for x in 1..=9{for pos in [[x,3,1],[x,3,9]]{ops.push(CodeOp::Set(pos,cobble));}}
                    for pos in [[5,1,4],[5,1,6],[5,3,4],[5,3,6],[4,1,5],[6,1,5],[4,3,5],[6,3,5]]{ops.push(CodeOp::Set(pos,cobble));}
                    for y in 1..=3{for pos in [[4,y,4],[6,y,4],[4,y,6],[6,y,6]]{ops.push(CodeOp::Set(pos,cobble));}}
                    ops.push(CodeOp::Set([5,3,5],default_state(t,"minecraft:wall_torch")?));
                    for z in 2..=8{
                        for x in [2,3]{ops.push(CodeOp::Set([x,3,z],planks));}
                        if z<=3||z>=7{for x in 4..=6{ops.push(CodeOp::Set([x,3,z],planks));}}
                        for x in [7,8]{ops.push(CodeOp::Set([x,3,z],planks));}
                    }
                    let ladder=state(t,"minecraft:ladder",&[("facing","west")])?;
                    for y in 1..=3{ops.push(CodeOp::Set([9,y,3],ladder));}
                    ops.push(CodeOp::LootChest([3,4,8],"minecraft:chests/stronghold_crossing"));
                }
                // Native random type 3 and 4 have no extra decoration.
                3|4=>{},
                n=>return Err(fail(format!("invalid room crossing variant {n}"))),
            }
        }
        (K::Library,StrongholdPieceFields::Library{tall})=>{
            let height=if tall{11}else{6};
            ops.push(CodeOp::Smooth([0,0,0],[13,height-1,14],true));
            stronghold_small_door(t,&mut ops,p.door,[4,1,0])?;
            let cobweb=default_state(t,"minecraft:cobweb")?;
            ops.push(CodeOp::MaybeBox([2,1,1],[11,4,13],cobweb,cobweb,0.07,false,false));
            let planks=default_state(t,"minecraft:oak_planks")?;
            let bookshelf=default_state(t,"minecraft:bookshelf")?;
            let torch_east=state(t,"minecraft:wall_torch",&[("facing","east")])?;
            let torch_west=state(t,"minecraft:wall_torch",&[("facing","west")])?;
            for z in 1..=13{
                if (z-1)%4==0{
                    ops.push(CodeOp::Box([1,1,z],[1,4,z],planks,planks,false));
                    ops.push(CodeOp::Box([12,1,z],[12,4,z],planks,planks,false));
                    ops.push(CodeOp::Set([2,3,z],torch_east));
                    ops.push(CodeOp::Set([11,3,z],torch_west));
                    if tall{
                        ops.push(CodeOp::Box([1,6,z],[1,9,z],planks,planks,false));
                        ops.push(CodeOp::Box([12,6,z],[12,9,z],planks,planks,false));
                    }
                }else{
                    ops.push(CodeOp::Box([1,1,z],[1,4,z],bookshelf,bookshelf,false));
                    ops.push(CodeOp::Box([12,1,z],[12,4,z],bookshelf,bookshelf,false));
                    if tall{
                        ops.push(CodeOp::Box([1,6,z],[1,9,z],bookshelf,bookshelf,false));
                        ops.push(CodeOp::Box([12,6,z],[12,9,z],bookshelf,bookshelf,false));
                    }
                }
            }
            for z in (3..12).step_by(2){
                ops.push(CodeOp::Box([3,1,z],[4,3,z],bookshelf,bookshelf,false));
                ops.push(CodeOp::Box([6,1,z],[7,3,z],bookshelf,bookshelf,false));
                ops.push(CodeOp::Box([9,1,z],[10,3,z],bookshelf,bookshelf,false));
            }
            if tall{
                ops.push(CodeOp::Box([1,5,1],[3,5,13],planks,planks,false));
                ops.push(CodeOp::Box([10,5,1],[12,5,13],planks,planks,false));
                ops.push(CodeOp::Box([4,5,1],[9,5,2],planks,planks,false));
                ops.push(CodeOp::Box([4,5,12],[9,5,13],planks,planks,false));
                for pos in [[9,5,11],[8,5,11],[9,5,10]]{ops.push(CodeOp::Set(pos,planks));}
                let f_we=state(t,"minecraft:oak_fence",&[("west","true"),("east","true")])?;
                let f_ns=state(t,"minecraft:oak_fence",&[("north","true"),("south","true")])?;
                let f_ne=state(t,"minecraft:oak_fence",&[("north","true"),("east","true")])?;
                let f_se=state(t,"minecraft:oak_fence",&[("south","true"),("east","true")])?;
                let f_nw=state(t,"minecraft:oak_fence",&[("north","true"),("west","true")])?;
                let f_sw=state(t,"minecraft:oak_fence",&[("south","true"),("west","true")])?;
                ops.push(CodeOp::Box([3,6,3],[3,6,11],f_ns,f_ns,false));
                ops.push(CodeOp::Box([10,6,3],[10,6,9],f_ns,f_ns,false));
                ops.push(CodeOp::Box([4,6,2],[9,6,2],f_we,f_we,false));
                ops.push(CodeOp::Box([4,6,12],[7,6,12],f_we,f_we,false));
                ops.push(CodeOp::Set([3,6,2],f_ne));
                ops.push(CodeOp::Set([3,6,12],f_se));
                ops.push(CodeOp::Set([10,6,2],f_nw));
                for i in 0..=2{
                    ops.push(CodeOp::Set([8+i,6,12-i],f_sw));
                    if i!=2{ops.push(CodeOp::Set([8+i,6,11-i],f_ne));}
                }
                let ladder=state(t,"minecraft:ladder",&[("facing","south")])?;
                for y in 1..=7{ops.push(CodeOp::Set([10,y,13],ladder));}
                let f_e=state(t,"minecraft:oak_fence",&[("east","true")])?;
                let f_w=state(t,"minecraft:oak_fence",&[("west","true")])?;
                let f_all=state(t,"minecraft:oak_fence",&[("north","true"),("south","true"),("west","true"),("east","true")])?;
                ops.push(CodeOp::Set([6,9,7],f_e));
                ops.push(CodeOp::Set([7,9,7],f_w));
                ops.push(CodeOp::Set([6,8,7],f_e));
                ops.push(CodeOp::Set([7,8,7],f_w));
                ops.push(CodeOp::Set([6,7,7],f_all));
                ops.push(CodeOp::Set([7,7,7],f_all));
                ops.push(CodeOp::Set([5,7,7],f_e));
                ops.push(CodeOp::Set([8,7,7],f_w));
                ops.push(CodeOp::Set([6,7,6],f_ne));
                ops.push(CodeOp::Set([6,7,8],f_se));
                ops.push(CodeOp::Set([7,7,6],f_nw));
                ops.push(CodeOp::Set([7,7,8],f_sw));
                let torch=default_state(t,"minecraft:torch")?;
                for pos in [[5,8,7],[8,8,7],[6,8,6],[6,8,8],[7,8,6],[7,8,8]]{ops.push(CodeOp::Set(pos,torch));}
            }
            ops.push(CodeOp::LootChest([3,3,5],"minecraft:chests/stronghold_library"));
            if tall{
                ops.push(CodeOp::Set([12,9,1],air));
                ops.push(CodeOp::LootChest([12,8,1],"minecraft:chests/stronghold_library"));
            }
        }
        (K::FillerCorridor,StrongholdPieceFields::Filler{steps})=>{
            for z in 0..i32::from(steps){
                for x in 0..=4{ops.push(CodeOp::Set([x,0,z],brick));}
                for y in 1..=3{for x in 0..=4{ops.push(CodeOp::Set([x,y,z],if x==0||x==4{brick}else{air}));}}
                for x in 0..=4{ops.push(CodeOp::Set([x,4,z],brick));}
            }
        }
        (kind,fields)=>return Err(fail(format!("no selected stronghold program for {kind:?}/{fields:?}"))),
    }
    Ok(ops)
}
fn grates(t:&BlockStateTransforms,origin:[i32;3])->AssetResult<Vec<([i32;3],u32)>>{
    let cave_air=default_state(t,"minecraft:cave_air")?;
    let west=state(t,"minecraft:iron_bars",&[("west","true")])?;
    let east=state(t,"minecraft:iron_bars",&[("east","true")])?;
    let both=state(t,"minecraft:iron_bars",&[("east","true"),("west","true")])?;
    // StrongholdPiece.generateSmallDoor(GRATES), actual 9 ordered writes.
    [[[1,0,0],[1,1,0]],[[0,0,0],[0,1,0]],[[0,2,0],[1,2,0]],[[2,2,0],[2,1,0]]]
        .into_iter().flatten().zip([cave_air,cave_air,west,west,both,both,both,east])
        .map(|(p,state)|Ok((offset(origin,p)?,state))).chain(std::iter::once(Ok((offset(origin,[2,0,0])?,east)))).collect()
}
struct Projection<'a>{
    assets:&'a WorldgenAssets,clip:P1Box,geometry:TemplateTransform,rotation:BlockRotation,mirror:BlockMirror,
    staged:BTreeMap<[i32;3],u32>,out:ChunkLargeStructureWrites,
}
impl<'a> Projection<'a>{
    fn state(&self,id:u32)->AssetResult<u32>{
        let t=&self.assets.transforms;
        let m=t.mirror(id,self.mirror).ok_or_else(||fail("large piece mirror state"))?;
        t.rotate(m,self.rotation).ok_or_else(||fail("large piece rotate state"))
    }
    fn absolute(&self,p:[i32;3])->AssetResult<[i32;3]>{self.geometry.block(p)}
    fn put_world(&mut self,p:[i32;3],state:u32)->AssetResult<()>{
        if !self.clip.contains(p){return Ok(());}
        let name=state_name(&self.assets.transforms,state)?;
        let id=self.out.block_writes.len();self.out.block_writes.push(LargeBlockWrite{local_x:p[0].rem_euclid(16)as u8,y:p[1],
            local_z:p[2].rem_euclid(16)as u8,state_id:state});
        self.out.events.push(LargePlacementEvent::Block(id));self.staged.insert(p,state);
        if matches!(name,"minecraft:nether_brick_fence"|"minecraft:torch"|"minecraft:wall_torch"|"minecraft:oak_fence"
            |"minecraft:spruce_fence"|"minecraft:dark_oak_fence"|"minecraft:pale_oak_fence"|"minecraft:acacia_fence"
            |"minecraft:birch_fence"|"minecraft:jungle_fence"|"minecraft:ladder"|"minecraft:iron_bars"){
            self.out.postprocess.insert(p);
        }
        Ok(())
    }
    fn put(&mut self,p:[i32;3],state:u32)->AssetResult<()>{self.put_world(self.absolute(p)?,self.state(state)?)}
    fn read(&self,p:[i32;3],terrain:&mut impl FnMut([i32;3])->AssetResult<LargeTerrainBlock>)->AssetResult<LargeTerrainBlock>{
        if let Some(&state_id)=self.staged.get(&p){
            return Ok(LargeTerrainBlock{state_id,liquid:matches!(state_name(&self.assets.transforms,state_id)?,"minecraft:water"|"minecraft:lava"),
                biome:None,ocean_floor_wg:None});
        }
        let old=terrain(p)?;state_name(&self.assets.transforms,old.state_id)?;Ok(old)
    }
    fn is_interior(&self,local:[i32;3],terrain:&mut impl FnMut([i32;3])->AssetResult<LargeTerrainBlock>)->AssetResult<bool>{
        let p=self.absolute([local[0],add(local[1],1)?,local[2]])?;
        if !self.clip.contains(p){return Ok(false);}
        let height=terrain(p)?.ocean_floor_wg.ok_or_else(||fail("native mineshaft OCEAN_FLOOR_WG height unavailable"))?;
        Ok(p[1]<height)
    }
    fn chest(&mut self,p:[i32;3],loot_table:&'static str,chest_state:Option<u32>,clears_flag:bool){
        if !self.clip.contains(p){return;}
        let i=self.out.chest_intents.len();
        self.out.chest_intents.push(LargeChestIntent{pos:p,loot_table,loot_seed:None,chest_state,clears_needed_flag:clears_flag});
        self.out.events.push(LargePlacementEvent::Chest(i));
    }
    fn spawner(&mut self,p:[i32;3],entity_id:&'static str)->AssetResult<()>{
        if !self.clip.contains(p){return Ok(());}
        require(entity_type::by_name(entity_id).is_some(),"unregistered spawner entity")?;
        let i=self.out.spawner_intents.len();
        self.out.spawner_intents.push(LargeSpawnerIntent{pos:p,entity_id,mark_attempted_before_create:true});
        self.out.events.push(LargePlacementEvent::Spawner(i));Ok(())
    }
    fn entity(&mut self,p:[i32;3],entity_id:&'static str,count:NativeEntityCount,elder:bool)->AssetResult<()>{
        require(self.clip.contains(p)&&entity_type::by_name(entity_id).is_some(),"unregistered or out-of-clip native entity intent")?;
        let i=self.out.entity_intents.len();
        self.out.entity_intents.push(LargeEntityIntent{pos:p,entity_id,persistent:!elder,clear_marker_after_native_creation:!elder,count,heal_to_max:elder});
        self.out.events.push(LargePlacementEvent::Entity(i));Ok(())
    }
    fn run(&mut self,ops:Vec<CodeOp>,chest_needed:bool,spawner_placed:bool,
        terrain:&mut impl FnMut([i32;3])->AssetResult<LargeTerrainBlock>,
        random:&mut impl FnMut(LargeRandomRequest)->AssetResult<LargeRandomDraw>)->AssetResult<()>{
        let t=&self.assets.transforms;
        let mut eyes=None;
        for op in ops{
            match op{
                CodeOp::Set(p,id)=>self.put(p,id)?,
                CodeOp::Box(a,b,outer,inner,skip_air)=>{
                    let outer=self.state(outer)?;let inner=self.state(inner)?;
                    for y in a[1]..=b[1]{for x in a[0]..=b[0]{for z in a[2]..=b[2]{
                        let p=self.absolute([x,y,z])?;if !self.clip.contains(p){continue;}
                        if skip_air&&block_meta(self.read(p,terrain)?.state_id).is_air(){continue;}
                        let edge=x==a[0]||x==b[0]||y==a[1]||y==b[1]||z==a[2]||z==b[2];
                        self.put_world(p,if edge{outer}else{inner})?;
                    }}}
                }
                CodeOp::Support(local,id)=>{
                    let mut p=self.absolute(local)?;
                    // fillColumnDown first checks that the highest local
                    // point is inside current clip, then descends actual
                    // air, liquid, glow lichen or sea grass to minY+1.
                    if !self.clip.contains(p){continue;}
                    while p[1]>P1Box::min(&self.clip)[1]+1{
                        let old=self.read(p,terrain)?;
                        let name=state_name(t,old.state_id)?;
                        if !old.liquid&&!matches!(name,"minecraft:air"|"minecraft:cave_air"|"minecraft:void_air"
                            |"minecraft:glow_lichen"|"minecraft:seagrass"|"minecraft:tall_seagrass"){break;}
                        self.put_world(p,id)?;p[1]-=1;
                    }
                }
                CodeOp::Smooth(a,b,skip_air)=>{
                    let cracked=default_state(t,"minecraft:cracked_stone_bricks")?;
                    let mossy=default_state(t,"minecraft:mossy_stone_bricks")?;
                    let infested=default_state(t,"minecraft:infested_stone_bricks")?;
                    let brick=default_state(t,"minecraft:stone_bricks")?;
                    let cave=default_state(t,"minecraft:cave_air")?;
                    for y in a[1]..=b[1]{for x in a[0]..=b[0]{for z in a[2]..=b[2]{
                        let p=self.absolute([x,y,z])?;
                        // Native getBlock outside clip returns air. With
                        // skipAir false, selector draws even outside clip.
                        if skip_air&&(!self.clip.contains(p)||block_meta(self.read(p,terrain)?.state_id).is_air()){continue;}
                        let edge=x==a[0]||x==b[0]||y==a[1]||y==b[1]||z==a[2]||z==b[2];
                        let id=if edge{let f=next_float(random)?;if f<0.2{cracked}else if f<0.5{mossy}else if f<0.55{infested}else{brick}}else{cave};
                        self.put_world(p,id)?;
                    }}}
                }
                CodeOp::Grates(p)=>{for(q,id)in grates(t,p)?{self.put(q,id)?;}}
                CodeOp::EyeDraws=>{
                    require(eyes.is_none(),"duplicate portal-eye trial group")?;
                    let mut e=[false;12];for eye in &mut e{*eye=next_float(random)?>0.9;}
                    eyes=Some(e);
                }
                CodeOp::EyeFrame(p,no,yes,i)=>{
                    let yes_trial=eyes.as_ref().and_then(|e|e.get(i)).copied().ok_or_else(||fail("missing portal eye draw"))?;
                    self.put(p,if yes_trial{yes}else{no})?;
                }
                CodeOp::FullPortal(p)=>{
                    if eyes.ok_or_else(||fail("missing portal eye trials"))?.iter().all(|&e|e){self.put(p,default_state(t,"minecraft:end_portal")?)?;}
                }
                CodeOp::MaybeSet(p,id,chance)=>{if next_float(random)?<chance{self.put(p,id)?;}}
                CodeOp::MaybeBox(a,b,outer,inner,chance,skip_air,inside_only)=>{
                    let outer=self.state(outer)?;let inner=self.state(inner)?;
                    for y in a[1]..=b[1]{for x in a[0]..=b[0]{for z in a[2]..=b[2]{
                        if next_float(random)?>chance{continue;}
                        let p=self.absolute([x,y,z])?;
                        if skip_air&&(!self.clip.contains(p)||block_meta(self.read(p,terrain)?.state_id).is_air()){continue;}
                        if inside_only&&!self.is_interior([x,y,z],terrain)?{continue;}
                        let edge=x==a[0]||x==b[0]||y==a[1]||y==b[1]||z==a[2]||z==b[2];
                        self.put_world(p,if edge{outer}else{inner})?;
                    }}}
                }
                CodeOp::Chest(p,table)=>{
                    if chest_needed{self.chest(self.absolute(p)?,table,None,true);}
                }
                CodeOp::LootChest(p,table)=>self.chest(self.absolute(p)?,table,None,false),
                CodeOp::Spawner(p,entity)=>{
                    if !spawner_placed{self.spawner(self.absolute(p)?,entity)?;}
                }
                CodeOp::FluidTick(p)=>{
                    let p=self.absolute(p)?;if self.clip.contains(p){self.out.events.push(LargePlacementEvent::FluidTick(p));}
                }
                CodeOp::FillOnly(a,b,id)=>{
                    let water=default_state(t,"minecraft:water")?;
                    for y in a[1]..=b[1]{for x in a[0]..=b[0]{for z in a[2]..=b[2]{
                        let p=self.absolute([x,y,z])?;
                        if self.clip.contains(p)&&self.read(p,terrain)?.state_id==water{self.put_world(p,id)?;}
                    }}}
                }
                CodeOp::WaterBox(a,b)=>{
                    let water=default_state(t,"minecraft:water")?;let air=default_state(t,"minecraft:air")?;
                    let sea=self.assets.noise_settings.get("minecraft:overworld").ok_or_else(||fail("missing monument sea level settings"))?.sea_level;
                    for y in a[1]..=b[1]{for x in a[0]..=b[0]{for z in a[2]..=b[2]{
                        let p=self.absolute([x,y,z])?;if !self.clip.contains(p){continue;}
                        let old=self.read(p,terrain)?.state_id;
                        if matches!(state_name(t,old)?,"minecraft:ice"|"minecraft:packed_ice"|"minecraft:blue_ice"|"minecraft:water"){continue;}
                        self.put_world(p,if p[1]>=sea&&old!=water{air}else{water})?;
                    }}}
                }
                CodeOp::Elder(p)=>{
                    let p=self.absolute(p)?;
                    if self.clip.contains(p){self.entity(p,"minecraft:elder_guardian",NativeEntityCount::One,true)?;}
                }
            }
        }
        Ok(())
    }
    fn mansion(&mut self,template:&str,transform:TemplateTransform)->AssetResult<()>{
        use crate::worldgen_p1::{prepare_template_geometry,TemplateGeometryMode};
        let raw=self.assets.templates.get(template)?;
        // All 73 pinned mansion templates have one palette and no raw
        // entities. Native makeSettings ignores entities, ignores structure
        // blocks only (not air), and has no jigsaw replacement processors.
        require(raw.palettes.len()==1&&raw.entities.is_empty(),"mansion template differs from pinned inventory")?;
        let geometry=prepare_template_geometry(self.assets,template,0,transform,TemplateGeometryMode::Single,true)?;
        let mut nbt=Vec::new();
        for block in geometry.blocks{
            if !self.clip.contains(block.position){continue;}
            self.put_world(block.position,block.state)?;
            if let Some(value)=block.nbt{nbt.push((block.position,value));}
        }
        self.out.template_intents.push(LargeTemplateIntent{template:template.to_owned(),transform,block_entities:nbt});
        for marker in geometry.data_markers{
            let p=marker.position;if !self.clip.contains(p){continue;}
            let data=marker.nbt.as_ref().and_then(|v|v.get_str("metadata")).ok_or_else(||fail("missing mansion marker metadata"))?;
            if data.starts_with("Chest"){
                let facing=match data{"ChestWest"=>"west","ChestEast"=>"east","ChestSouth"=>"south","ChestNorth"=>"north",
                    other=>return Err(fail(format!("unknown mansion chest marker {other}")))};
                // Source rotates marker facing ONLY, not the template mirror.
                let id=state(&self.assets.transforms,"minecraft:chest",&[("facing",facing)])?;
                let id=self.assets.transforms.rotate(id,transform.rotation).ok_or_else(||fail("mansion chest marker rotation"))?;
                self.chest(p,"minecraft:chests/woodland_mansion",Some(id),false);
            }else if data=="Mage"{self.entity(p,"minecraft:evoker",NativeEntityCount::One,false)?;}
            else if data=="Warrior"{self.entity(p,"minecraft:vindicator",NativeEntityCount::One,false)?;}
            else if data=="Group of Allays"{self.entity(p,"minecraft:allay",NativeEntityCount::MansionAllayGroup,false)?;}
            else{return Err(fail(format!("unknown pinned mansion marker {data}")));}
        }
        Ok(())
    }
}
impl LargeStructurePlacementPlan{
    /// Generate one selected piece's exact chunk-clipped data. The owner
    /// uses the supplied real decoration RNG and preimage; between pieces
    /// it must apply the previous ordered events and consume native BE/
    /// entity RNG outcomes before proceeding. No synthesized loot seed.
    pub fn rasterize_piece_chunk(&self,assets:&WorldgenAssets,piece_index:usize,target:LargeRasterChunk,
        mut terrain:impl FnMut([i32;3])->AssetResult<LargeTerrainBlock>,
        mut random:impl FnMut(LargeRandomRequest)->AssetResult<LargeRandomDraw>)->AssetResult<ChunkLargeStructureWrites>{
        let LargeRasterChunk{chunk_x,chunk_z,min_y,height}=target;
        require(height>0&&height<=4096,"invalid native dimension range")?;
        let x=chunk_x.checked_mul(16).ok_or_else(||fail("chunk x overflow"))?;
        let z=chunk_z.checked_mul(16).ok_or_else(||fail("chunk z overflow"))?;
        let clip=P1Box::half_open([x,min_y,z],[add(x,16)?,add(min_y,height)?,add(z,16)?])?;
        let piece=self.pieces.get(piece_index).ok_or_else(||fail("selected piece index out of bounds"))?;
        if piece.bounds.intersection(clip).is_none(){return Ok(ChunkLargeStructureWrites::default());}
        let geometry=if let Some(d)=piece.orientation{d.coordinate_transform(piece.bounds)}
            else{TemplateTransform{origin:[0;3],pivot:[0;3],rotation:BlockRotation::None,mirror:BlockMirror::None}};
        let mut p=Projection{assets,clip,geometry,rotation:piece.rotation,mirror:piece.mirror,staged:BTreeMap::new(),out:ChunkLargeStructureWrites::default()};
        match &piece.program{
            PieceProgram::Fortress(kind,flags)=>{
                let ops=fortress_geometry(*kind,*flags,&assets.transforms)?;
                p.run(ops,matches!(flags,FortressPieceState::Chest{needed:true}),matches!(flags,FortressPieceState::Spawner{placed:true}),
                    &mut terrain,&mut random)?;
            }
            PieceProgram::PortalRoom{spawner_placed}=>{
                p.run(stronghold_portal_geometry(&assets.transforms)?,false,*spawner_placed,&mut terrain,&mut random)?;
            }
            PieceProgram::StrongholdSelected(piece,chest_placed)=>{
                p.run(stronghold_selected_geometry(&assets.transforms,*piece)?,!*chest_placed,false,&mut terrain,&mut random)?;
            }
            PieceProgram::MineshaftRoom{kind,entrances}=>p.mineshaft_room(piece.bounds,*kind,entrances,&mut terrain)?,
            PieceProgram::MineshaftCorridor{kind,has_rails,spider_corridor,spawner_placed,sections}=>{
                p.mineshaft_corridor(piece.bounds,*kind,MineshaftCorridorSpec{has_rails:*has_rails,spider_corridor:*spider_corridor,spawner_placed:*spawner_placed,sections:*sections},&mut terrain,&mut random)?;
            }
            PieceProgram::MineshaftCrossing{kind,two_floors}=>p.mineshaft_crossing(piece.bounds,*kind,*two_floors,&mut terrain)?,
            PieceProgram::MineshaftStairs(kind)=>p.mineshaft_stairs(piece.bounds,*kind,&mut terrain)?,
            PieceProgram::MonumentBuilding=>p.monument_building(piece.bounds,&mut terrain,&mut random)?,
            PieceProgram::MonumentRoom(kind)=>{
                let ops=monument_geometry(&assets.transforms,*kind)?;
                p.run(ops,false,false,&mut terrain,&mut random)?;
            }
            PieceProgram::MonumentFitted(spec)=>p.monument_fitted(*spec,&mut terrain,&mut random)?,
            PieceProgram::MansionTemplate{template,transform}=>p.mansion(template,*transform)?,
        }
        Ok(p.out)
    }
    /// Concrete ordered chunk projection for selected pieces. after_piece
    /// must reconcile that piece's actual native writes/receipts and RNG
    /// with the read/random owner before the following piece's draws.
    /// This API is not wired to the native runtime by this module.
    pub fn rasterize_chunk(&self,assets:&WorldgenAssets,target:LargeRasterChunk,
        mut terrain:impl FnMut([i32;3])->AssetResult<LargeTerrainBlock>,
        mut random:impl FnMut(LargeRandomRequest)->AssetResult<LargeRandomDraw>,
        mut after_piece:impl FnMut(usize,&mut ChunkLargeStructureWrites)->AssetResult<()>)->AssetResult<ChunkLargeStructureWrites>{
        let mut result=ChunkLargeStructureWrites::default();
        for i in 0..self.pieces.len(){
            let mut writes=self.rasterize_piece_chunk(assets,i,target,&mut terrain,&mut random)?;
            after_piece(i,&mut writes)?;
            let b=result.block_writes.len();let c=result.chest_intents.len();let s=result.spawner_intents.len();let e=result.entity_intents.len();
            for event in writes.events{
                result.events.push(match event{
                    LargePlacementEvent::Block(i)=>LargePlacementEvent::Block(b+i),
                    LargePlacementEvent::Chest(i)=>LargePlacementEvent::Chest(c+i),
                    LargePlacementEvent::Spawner(i)=>LargePlacementEvent::Spawner(s+i),
                    LargePlacementEvent::Entity(i)=>LargePlacementEvent::Entity(e+i),
                    LargePlacementEvent::FluidTick(pos)=>LargePlacementEvent::FluidTick(pos),
                });
            }
            result.block_writes.extend(writes.block_writes);result.chest_intents.extend(writes.chest_intents);
            result.spawner_intents.extend(writes.spawner_intents);result.entity_intents.extend(writes.entity_intents);
            result.template_intents.extend(writes.template_intents);result.postprocess.extend(writes.postprocess);
        }
        Ok(result)
    }
}

// Pin: OceanMonumentCoreRoom, Penthouse and both saved WingRoom mainDesign
// postProcess sequences. Source constant loops expanded; water and fill-
// only conditions use the actual owner/preimage state.
fn monument_core(t:&BlockStateTransforms)->AssetResult<Vec<CodeOp>>{
    let dark_prismarine=default_state(t,"minecraft:dark_prismarine")?;
    let gold_block=default_state(t,"minecraft:gold_block")?;
    let prismarine=default_state(t,"minecraft:prismarine")?;
    let prismarine_bricks=default_state(t,"minecraft:prismarine_bricks")?;
    let sea_lantern=default_state(t,"minecraft:sea_lantern")?;
    Ok(vec![
        CodeOp::FillOnly([1,8,0],[14,8,14],prismarine),
        CodeOp::Box([0,7,0],[0,7,15],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([15,7,0],[15,7,15],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([1,7,0],[15,7,0],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([1,7,15],[14,7,15],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([0,1,0],[0,1,1],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([0,1,6],[0,1,9],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([0,1,14],[0,1,15],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([15,1,0],[15,1,1],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([15,1,6],[15,1,9],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([15,1,14],[15,1,15],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([1,1,0],[1,1,0],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([6,1,0],[9,1,0],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([14,1,0],[14,1,0],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([1,1,15],[14,1,15],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([0,2,0],[0,2,1],prismarine,prismarine,false),
        CodeOp::Box([0,2,6],[0,2,9],prismarine,prismarine,false),
        CodeOp::Box([0,2,14],[0,2,15],prismarine,prismarine,false),
        CodeOp::Box([15,2,0],[15,2,1],prismarine,prismarine,false),
        CodeOp::Box([15,2,6],[15,2,9],prismarine,prismarine,false),
        CodeOp::Box([15,2,14],[15,2,15],prismarine,prismarine,false),
        CodeOp::Box([1,2,0],[1,2,0],prismarine,prismarine,false),
        CodeOp::Box([6,2,0],[9,2,0],prismarine,prismarine,false),
        CodeOp::Box([14,2,0],[14,2,0],prismarine,prismarine,false),
        CodeOp::Box([1,2,15],[14,2,15],prismarine,prismarine,false),
        CodeOp::Box([0,3,0],[0,3,1],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([0,3,6],[0,3,9],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([0,3,14],[0,3,15],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([15,3,0],[15,3,1],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([15,3,6],[15,3,9],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([15,3,14],[15,3,15],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([1,3,0],[1,3,0],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([6,3,0],[9,3,0],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([14,3,0],[14,3,0],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([1,3,15],[14,3,15],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([0,4,0],[0,4,1],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([0,4,6],[0,4,9],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([0,4,14],[0,4,15],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([15,4,0],[15,4,1],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([15,4,6],[15,4,9],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([15,4,14],[15,4,15],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([1,4,0],[1,4,0],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([6,4,0],[9,4,0],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([14,4,0],[14,4,0],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([1,4,15],[14,4,15],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([0,5,0],[0,5,1],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([0,5,6],[0,5,9],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([0,5,14],[0,5,15],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([15,5,0],[15,5,1],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([15,5,6],[15,5,9],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([15,5,14],[15,5,15],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([1,5,0],[1,5,0],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([6,5,0],[9,5,0],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([14,5,0],[14,5,0],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([1,5,15],[14,5,15],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([0,6,0],[0,6,1],prismarine,prismarine,false),
        CodeOp::Box([0,6,6],[0,6,9],prismarine,prismarine,false),
        CodeOp::Box([0,6,14],[0,6,15],prismarine,prismarine,false),
        CodeOp::Box([15,6,0],[15,6,1],prismarine,prismarine,false),
        CodeOp::Box([15,6,6],[15,6,9],prismarine,prismarine,false),
        CodeOp::Box([15,6,14],[15,6,15],prismarine,prismarine,false),
        CodeOp::Box([1,6,0],[1,6,0],prismarine,prismarine,false),
        CodeOp::Box([6,6,0],[9,6,0],prismarine,prismarine,false),
        CodeOp::Box([14,6,0],[14,6,0],prismarine,prismarine,false),
        CodeOp::Box([1,6,15],[14,6,15],prismarine,prismarine,false),
        CodeOp::Box([6,3,6],[9,6,9],dark_prismarine,dark_prismarine,false),
        CodeOp::Box([7,4,7],[8,5,8],gold_block,gold_block,false),
        CodeOp::Set([6,3,6],sea_lantern),
        CodeOp::Set([6,3,9],sea_lantern),
        CodeOp::Set([9,3,6],sea_lantern),
        CodeOp::Set([9,3,9],sea_lantern),
        CodeOp::Set([6,6,6],sea_lantern),
        CodeOp::Set([6,6,9],sea_lantern),
        CodeOp::Set([9,6,6],sea_lantern),
        CodeOp::Set([9,6,9],sea_lantern),
        CodeOp::Box([5,1,6],[5,2,6],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([5,1,9],[5,2,9],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([10,1,6],[10,2,6],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([10,1,9],[10,2,9],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([6,1,5],[6,2,5],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([9,1,5],[9,2,5],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([6,1,10],[6,2,10],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([9,1,10],[9,2,10],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([5,2,5],[5,6,5],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([5,2,10],[5,6,10],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([10,2,5],[10,6,5],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([10,2,10],[10,6,10],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([5,7,1],[5,7,6],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([10,7,1],[10,7,6],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([5,7,9],[5,7,14],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([10,7,9],[10,7,14],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([1,7,5],[6,7,5],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([1,7,10],[6,7,10],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([9,7,5],[14,7,5],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([9,7,10],[14,7,10],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([2,1,2],[2,1,3],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([3,1,2],[3,1,2],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([13,1,2],[13,1,3],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([12,1,2],[12,1,2],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([2,1,12],[2,1,13],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([3,1,13],[3,1,13],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([13,1,12],[13,1,13],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([12,1,13],[12,1,13],prismarine_bricks,prismarine_bricks,false),
    ])
}
fn monument_penthouse(t:&BlockStateTransforms)->AssetResult<Vec<CodeOp>>{
    let dark_prismarine=default_state(t,"minecraft:dark_prismarine")?;
    let prismarine=default_state(t,"minecraft:prismarine")?;
    let prismarine_bricks=default_state(t,"minecraft:prismarine_bricks")?;
    let sea_lantern=default_state(t,"minecraft:sea_lantern")?;
    Ok(vec![
        CodeOp::Box([2,-1,2],[11,-1,11],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([0,-1,0],[1,-1,11],prismarine,prismarine,false),
        CodeOp::Box([12,-1,0],[13,-1,11],prismarine,prismarine,false),
        CodeOp::Box([2,-1,0],[11,-1,1],prismarine,prismarine,false),
        CodeOp::Box([2,-1,12],[11,-1,13],prismarine,prismarine,false),
        CodeOp::Box([0,0,0],[0,0,13],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([13,0,0],[13,0,13],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([1,0,0],[12,0,0],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([1,0,13],[12,0,13],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Set([0,0,2],sea_lantern),
        CodeOp::Set([13,0,2],sea_lantern),
        CodeOp::Set([2,0,0],sea_lantern),
        CodeOp::Set([0,0,5],sea_lantern),
        CodeOp::Set([13,0,5],sea_lantern),
        CodeOp::Set([5,0,0],sea_lantern),
        CodeOp::Set([0,0,8],sea_lantern),
        CodeOp::Set([13,0,8],sea_lantern),
        CodeOp::Set([8,0,0],sea_lantern),
        CodeOp::Set([0,0,11],sea_lantern),
        CodeOp::Set([13,0,11],sea_lantern),
        CodeOp::Set([11,0,0],sea_lantern),
        CodeOp::Box([2,0,3],[4,0,9],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([9,0,3],[11,0,9],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([4,0,9],[9,0,11],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Set([5,0,8],prismarine_bricks),
        CodeOp::Set([8,0,8],prismarine_bricks),
        CodeOp::Set([10,0,10],prismarine_bricks),
        CodeOp::Set([3,0,10],prismarine_bricks),
        CodeOp::Box([3,0,3],[3,0,7],dark_prismarine,dark_prismarine,false),
        CodeOp::Box([10,0,3],[10,0,7],dark_prismarine,dark_prismarine,false),
        CodeOp::Box([6,0,10],[7,0,10],dark_prismarine,dark_prismarine,false),
        CodeOp::Box([3,0,2],[3,2,2],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([3,0,5],[3,2,5],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([3,0,8],[3,2,8],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([10,0,2],[10,2,2],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([10,0,5],[10,2,5],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([10,0,8],[10,2,8],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([5,0,10],[5,2,10],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([8,0,10],[8,2,10],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([6,-1,7],[7,-1,8],dark_prismarine,dark_prismarine,false),
        CodeOp::WaterBox([6,-1,3],[7,-1,4]),
        CodeOp::Elder([6,1,6]),
    ])
}
fn monument_wing_zero(t:&BlockStateTransforms)->AssetResult<Vec<CodeOp>>{
    let dark_prismarine=default_state(t,"minecraft:dark_prismarine")?;
    let prismarine_bricks=default_state(t,"minecraft:prismarine_bricks")?;
    let sea_lantern=default_state(t,"minecraft:sea_lantern")?;
    Ok(vec![
        CodeOp::Box([10,3,20],[12,3,20],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([9,2,19],[13,2,20],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([8,1,18],[14,1,20],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([7,0,17],[15,0,20],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([7,0,6],[15,0,16],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([6,0,6],[6,3,20],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([16,0,6],[16,3,20],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([7,1,7],[7,1,20],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([15,1,7],[15,1,20],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([7,1,6],[9,3,6],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([13,1,6],[15,3,6],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([8,1,7],[9,1,7],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([13,1,7],[14,1,7],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([9,0,5],[13,0,5],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([10,0,7],[12,0,7],dark_prismarine,dark_prismarine,false),
        CodeOp::Box([8,0,10],[8,0,12],dark_prismarine,dark_prismarine,false),
        CodeOp::Box([14,0,10],[14,0,12],dark_prismarine,dark_prismarine,false),
        CodeOp::Set([6,3,18],sea_lantern),
        CodeOp::Set([16,3,18],sea_lantern),
        CodeOp::Set([6,3,15],sea_lantern),
        CodeOp::Set([16,3,15],sea_lantern),
        CodeOp::Set([6,3,12],sea_lantern),
        CodeOp::Set([16,3,12],sea_lantern),
        CodeOp::Set([6,3,9],sea_lantern),
        CodeOp::Set([16,3,9],sea_lantern),
        CodeOp::Set([10,0,10],sea_lantern),
        CodeOp::Set([12,0,10],sea_lantern),
        CodeOp::Set([10,0,12],sea_lantern),
        CodeOp::Set([12,0,12],sea_lantern),
        CodeOp::Set([8,3,6],sea_lantern),
        CodeOp::Set([14,3,6],sea_lantern),
        CodeOp::Set([4,2,4],prismarine_bricks),
        CodeOp::Set([4,1,4],sea_lantern),
        CodeOp::Set([4,0,4],prismarine_bricks),
        CodeOp::Set([18,2,4],prismarine_bricks),
        CodeOp::Set([18,1,4],sea_lantern),
        CodeOp::Set([18,0,4],prismarine_bricks),
        CodeOp::Set([4,2,18],prismarine_bricks),
        CodeOp::Set([4,1,18],sea_lantern),
        CodeOp::Set([4,0,18],prismarine_bricks),
        CodeOp::Set([18,2,18],prismarine_bricks),
        CodeOp::Set([18,1,18],sea_lantern),
        CodeOp::Set([18,0,18],prismarine_bricks),
        CodeOp::Set([9,7,20],prismarine_bricks),
        CodeOp::Set([13,7,20],prismarine_bricks),
        CodeOp::Box([6,0,21],[7,4,21],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([15,0,21],[16,4,21],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Elder([11,2,16]),
    ])
}
fn monument_wing_one(t:&BlockStateTransforms)->AssetResult<Vec<CodeOp>>{
    let dark_prismarine=default_state(t,"minecraft:dark_prismarine")?;
    let prismarine_bricks=default_state(t,"minecraft:prismarine_bricks")?;
    let sea_lantern=default_state(t,"minecraft:sea_lantern")?;
    Ok(vec![
        CodeOp::Box([9,3,18],[13,3,20],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([9,0,18],[9,2,18],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([13,0,18],[13,2,18],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Set([9,6,20],prismarine_bricks),
        CodeOp::Set([9,5,20],sea_lantern),
        CodeOp::Set([9,4,20],prismarine_bricks),
        CodeOp::Set([13,6,20],prismarine_bricks),
        CodeOp::Set([13,5,20],sea_lantern),
        CodeOp::Set([13,4,20],prismarine_bricks),
        CodeOp::Box([7,3,7],[15,3,14],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([10,0,10],[10,6,10],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([10,0,12],[10,6,12],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Set([10,0,10],sea_lantern),
        CodeOp::Set([10,0,12],sea_lantern),
        CodeOp::Set([10,4,10],sea_lantern),
        CodeOp::Set([10,4,12],sea_lantern),
        CodeOp::Box([12,0,10],[12,6,10],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([12,0,12],[12,6,12],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Set([12,0,10],sea_lantern),
        CodeOp::Set([12,0,12],sea_lantern),
        CodeOp::Set([12,4,10],sea_lantern),
        CodeOp::Set([12,4,12],sea_lantern),
        CodeOp::Box([8,0,7],[8,2,7],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([8,0,14],[8,2,14],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([14,0,7],[14,2,7],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([14,0,14],[14,2,14],prismarine_bricks,prismarine_bricks,false),
        CodeOp::Box([8,3,8],[8,3,13],dark_prismarine,dark_prismarine,false),
        CodeOp::Box([14,3,8],[14,3,13],dark_prismarine,dark_prismarine,false),
        CodeOp::Elder([11,5,13]),
    ])
}

fn monument_geometry(t:&BlockStateTransforms,kind:MonumentRoom)->AssetResult<Vec<CodeOp>>{
    match kind{MonumentRoom::Core=>monument_core(t),MonumentRoom::Penthouse=>monument_penthouse(t),
        MonumentRoom::Wing{main_design:false}=>monument_wing_zero(t),MonumentRoom::Wing{main_design:true}=>monument_wing_one(t)}
}
impl Projection<'_>{
    /// MineShaftPiece.isInInvalidLocation: selected piece expanded one
    /// block, restricted to current clip, actual blocking biome at center
    /// and actual liquid predicate on all six shell faces.
    fn mineshaft_invalid(&self,bounds:P1Box,terrain:&mut impl FnMut([i32;3])->AssetResult<LargeTerrainBlock>)->AssetResult<bool>{
        let lo=offset(P1Box::min(&bounds),[-1;3])?;let hi=offset(bounds.max_inclusive(),[1;3])?;
        let Some(area)=P1Box::from_inclusive(lo,hi)?.intersection(self.clip) else{return Ok(true);};
        let [x0,y0,z0]=P1Box::min(&area);let [x1,y1,z1]=area.max_inclusive();
        let mid=[((i64::from(x0)+i64::from(x1))/2)as i32,((i64::from(y0)+i64::from(y1))/2)as i32,((i64::from(z0)+i64::from(z1))/2)as i32];
        let actual=terrain(mid)?.biome.ok_or_else(||fail("native mineshaft shell biome unavailable"))?;
        require(self.assets.biomes.contains_key(&actual),"native mineshaft biome not registered")?;
        let tag=self.assets.biome_tags.get("minecraft:mineshaft_blocking").ok_or_else(||fail("missing pinned mineshaft_blocking biome tag"))?;
        if tag.contains(&actual){return Ok(true);}
        for x in x0..=x1{for z in z0..=z1{if terrain([x,y0,z])?.liquid||terrain([x,y1,z])?.liquid{return Ok(true);}}}
        for x in x0..=x1{for y in y0..=y1{if terrain([x,y,z0])?.liquid||terrain([x,y,z1])?.liquid{return Ok(true);}}}
        for z in z0..=z1{for y in y0..=y1{if terrain([x0,y,z])?.liquid||terrain([x1,y,z])?.liquid{return Ok(true);}}}
        Ok(false)
    }
    fn mineshaft_stairs(&mut self,bounds:P1Box,kind:MineshaftType,terrain:&mut impl FnMut([i32;3])->AssetResult<LargeTerrainBlock>)->AssetResult<()>{
        if self.mineshaft_invalid(bounds,terrain)?{return Ok(());}
        let t=&self.assets.transforms;
        let cave=default_state(t,"minecraft:cave_air")?;
        let mut ops=vec![([0,5,0],[2,7,1]),([0,0,7],[2,2,8])];
        for i in 0..5{ops.push(([0,5-i-i32::from(i<4),2+i],[2,7-i,2+i]));}
        for (a,b) in ops{self.mineshaft_box(a,b,cave,cave,kind,terrain)?;}
        Ok(())
    }
    fn mineshaft_can_replace(&self,world_pos:[i32;3],kind:MineshaftType,terrain:&mut impl FnMut([i32;3])->AssetResult<LargeTerrainBlock>)->AssetResult<bool>{
        if !self.clip.contains(world_pos){return Ok(true);}
        let old=self.read(world_pos,terrain)?.state_id;
        let name=state_name(&self.assets.transforms,old)?;
        Ok(name!="minecraft:iron_chain"&&!kind.support_blocks().contains(&name))
    }
    fn mineshaft_put(&mut self,local:[i32;3],state_id:u32,kind:MineshaftType,terrain:&mut impl FnMut([i32;3])->AssetResult<LargeTerrainBlock>)->AssetResult<()>{
        let p=self.absolute(local)?;
        if !self.clip.contains(p)||!self.mineshaft_can_replace(p,kind,terrain)?{return Ok(());}
        self.put_world(p,self.state(state_id)?)
    }
    fn mineshaft_box(&mut self,a:[i32;3],b:[i32;3],outer:u32,inner:u32,kind:MineshaftType,
        terrain:&mut impl FnMut([i32;3])->AssetResult<LargeTerrainBlock>)->AssetResult<()>{
        let outer=self.state(outer)?;let inner=self.state(inner)?;
        for y in a[1]..=b[1]{for x in a[0]..=b[0]{for z in a[2]..=b[2]{
            let p=self.absolute([x,y,z])?;
            if !self.clip.contains(p)||!self.mineshaft_can_replace(p,kind,terrain)?{continue;}
            let edge=x==a[0]||x==b[0]||y==a[1]||y==b[1]||z==a[2]||z==b[2];
            self.put_world(p,if edge{outer}else{inner})?;
        }}}
        Ok(())
    }
    fn mineshaft_maybe_box(&mut self,fill:MineshaftBoxFill,kind:MineshaftType,
        terrain:&mut impl FnMut([i32;3])->AssetResult<LargeTerrainBlock>,
        random:&mut impl FnMut(LargeRandomRequest)->AssetResult<LargeRandomDraw>)->AssetResult<()>{
        let MineshaftBoxFill{chance,a,b,outer,inner,inside_only}=fill;
        let outer=self.state(outer)?;let inner=self.state(inner)?;
        for y in a[1]..=b[1]{for x in a[0]..=b[0]{for z in a[2]..=b[2]{
            if next_float(random)?>chance{continue;}
            if inside_only&&!self.is_interior([x,y,z],terrain)?{continue;}
            let p=self.absolute([x,y,z])?;
            if !self.clip.contains(p)||!self.mineshaft_can_replace(p,kind,terrain)?{continue;}
            let edge=x==a[0]||x==b[0]||y==a[1]||y==b[1]||z==a[2]||z==b[2];
            self.put_world(p,if edge{outer}else{inner})?;
        }}}
        Ok(())
    }
    fn mineshaft_get_block(&self,local:[i32;3],terrain:&mut impl FnMut([i32;3])->AssetResult<LargeTerrainBlock>)->AssetResult<u32>{
        let p=self.absolute(local)?;
        if !self.clip.contains(p){return default_state(&self.assets.transforms,"minecraft:air");}
        Ok(self.read(p,terrain)?.state_id)
    }
    fn mineshaft_set_planks(&mut self,local:[i32;3],planks:u32,terrain:&mut impl FnMut([i32;3])->AssetResult<LargeTerrainBlock>)->AssetResult<()>{
        if !self.is_interior(local,terrain)?{return Ok(());}
        let p=self.absolute(local)?;
        if !self.clip.contains(p){return Ok(());}
        let old=self.read(p,terrain)?.state_id;
        if !state_is_face_sturdy(old,SturdyFace263::Up,SturdySupport263::Full){self.put_world(p,planks)?;}
        Ok(())
    }
    fn mineshaft_room(&mut self,bounds:P1Box,kind:MineshaftType,entrances:&[P1Box],
        terrain:&mut impl FnMut([i32;3])->AssetResult<LargeTerrainBlock>)->AssetResult<()>{
        if self.mineshaft_invalid(bounds,terrain)?{return Ok(());}
        let cave=default_state(&self.assets.transforms,"minecraft:cave_air")?;
        let lo=P1Box::min(&bounds);let hi=bounds.max_inclusive();
        self.mineshaft_box([lo[0],add(lo[1],1)?,lo[2]],[hi[0],add(lo[1],3)?.min(hi[1]),hi[2]],cave,cave,kind,terrain)?;
        for e in entrances{
            let elo=P1Box::min(e);let ehi=e.max_inclusive();
            self.mineshaft_box([elo[0],add(ehi[1],-2)?,elo[2]],[ehi[0],ehi[1],ehi[2]],cave,cave,kind,terrain)?;
        }
        // StructurePiece.generateUpperHalfSphere exact f32 ellipse check.
        let y0=add(lo[1],4)?;
        if y0<=hi[1]{
            let sx=(hi[0]-lo[0]+1) as f32;let sy=(hi[1]-y0+1) as f32;let sz=(hi[2]-lo[2]+1) as f32;
            let cx=lo[0] as f32+sx/2.0;let cz=lo[2] as f32+sz/2.0;
            for y in y0..=hi[1]{
                let dy=(y-y0) as f32/sy;
                for x in lo[0]..=hi[0]{
                    let dx=(x as f32-cx)/(sx*0.5);
                    for z in lo[2]..=hi[2]{
                        let dz=(z as f32-cz)/(sz*0.5);
                        if dx*dx+dy*dy+dz*dz<=1.05{self.mineshaft_put([x,y,z],cave,kind,terrain)?;}
                    }
                }
            }
        }
        Ok(())
    }
    fn mineshaft_has_sturdy_neighbours(&self,local:[i32;3],required:usize,
        terrain:&mut impl FnMut([i32;3])->AssetResult<LargeTerrainBlock>)->AssetResult<bool>{
        let base=self.absolute(local)?;
        let mut count=0usize;
        let dirs=[
            ([0,-1,0],SturdyFace263::Up),([0,1,0],SturdyFace263::Down),
            ([0,0,-1],SturdyFace263::South),([0,0,1],SturdyFace263::North),
            ([-1,0,0],SturdyFace263::East),([1,0,0],SturdyFace263::West),
        ];
        for (delta,opp_face) in dirs{
            let n=offset(base,delta)?;
            if self.clip.contains(n)&&state_is_face_sturdy(self.read(n,terrain)?.state_id,opp_face,SturdySupport263::Full){
                count+=1;if count>=required{return Ok(true);}
            }
        }
        Ok(false)
    }
    fn mineshaft_fill_pillar_or_chain(&mut self,wood:u32,fence:u32,local:[i32;3],
        terrain:&mut impl FnMut([i32;3])->AssetResult<LargeTerrainBlock>)->AssetResult<()>{
        let pos=self.absolute(local)?;
        if !self.clip.contains(pos){return Ok(());}
        let base_y=pos[1];
        let min_y=P1Box::min(&self.clip)[1];
        let max_y=self.clip.max_exclusive()[1]-1;
        let chain=default_state(&self.assets.transforms,"minecraft:iron_chain")?;
        let mut dist=1i32;
        let mut go_down=true;let mut go_up=true;
        while go_down||go_up{
            if go_down{
                let y=base_y-dist;
                let cur=self.read([pos[0],y,pos[2]],terrain)?;
                let name=state_name(&self.assets.transforms,cur.state_id)?;
                let replaceable=is_replaceable_by_structures(name,cur.liquid)&&name!="minecraft:lava";
                if !replaceable&&state_is_face_sturdy(cur.state_id,SturdyFace263::Up,SturdySupport263::Full){
                    for fy in (y+1)..base_y{self.put_world([pos[0],fy,pos[2]],wood)?;}
                    return Ok(());
                }
                go_down=dist<=20&&replaceable&&y>min_y+1;
            }
            if go_up{
                let y=base_y+dist;
                let cur=self.read([pos[0],y,pos[2]],terrain)?;
                let name=state_name(&self.assets.transforms,cur.state_id)?;
                let replaceable=is_replaceable_by_structures(name,cur.liquid);
                if !replaceable&&state_is_face_sturdy(cur.state_id,SturdyFace263::Down,SturdySupport263::Center)&&!is_falling_block(name){
                    self.put_world([pos[0],base_y+1,pos[2]],fence)?;
                    for fy in (base_y+2)..y{self.put_world([pos[0],fy,pos[2]],chain)?;}
                    return Ok(());
                }
                go_up=dist<=50&&replaceable&&y<max_y;
            }
            dist+=1;
        }
        Ok(())
    }
    fn mineshaft_double_support(&mut self,x:i32,y:i32,z:i32,kind:MineshaftType,
        terrain:&mut impl FnMut([i32;3])->AssetResult<LargeTerrainBlock>)->AssetResult<()>{
        let [wood_name,planks_name,fence_name]=kind.support_blocks();
        let wood=default_state(&self.assets.transforms,wood_name)?;
        let fence=default_state(&self.assets.transforms,fence_name)?;
        for sx in [x,x+2]{
            let cur=self.mineshaft_get_block([sx,y,z],terrain)?;
            if state_name(&self.assets.transforms,cur)?==planks_name{
                self.mineshaft_fill_pillar_or_chain(wood,fence,[sx,y,z],terrain)?;
            }
        }
        Ok(())
    }
    fn mineshaft_create_chest(&mut self,local:[i32;3],kind:MineshaftType,
        terrain:&mut impl FnMut([i32;3])->AssetResult<LargeTerrainBlock>,
        random:&mut impl FnMut(LargeRandomRequest)->AssetResult<LargeRandomDraw>)->AssetResult<()>{
        let p=self.absolute(local)?;
        if !self.clip.contains(p){return Ok(());}
        let here=self.read(p,terrain)?.state_id;
        let below=self.read([p[0],add(p[1],-1)?,p[2]],terrain)?.state_id;
        if block_meta(here).is_air()&&!block_meta(below).is_air(){
            let shape=if next_boolean(random)?{"north_south"}else{"east_west"};
            let rail=state(&self.assets.transforms,"minecraft:rail",&[("shape",shape)])?;
            self.mineshaft_put(local,rail,kind,terrain)?;
            self.chest(p,"minecraft:chests/abandoned_mineshaft",None,false);
            require(entity_type::by_name("minecraft:chest_minecart").is_some(),"unregistered chest_minecart entity")?;
            let i=self.out.entity_intents.len();
            self.out.entity_intents.push(LargeEntityIntent{pos:p,entity_id:"minecraft:chest_minecart",
                persistent:false,clear_marker_after_native_creation:false,count:NativeEntityCount::One,heal_to_max:false});
            self.out.events.push(LargePlacementEvent::Entity(i));
        }
        Ok(())
    }
    fn mineshaft_corridor(&mut self,bounds:P1Box,kind:MineshaftType,spec:MineshaftCorridorSpec,
        terrain:&mut impl FnMut([i32;3])->AssetResult<LargeTerrainBlock>,
        random:&mut impl FnMut(LargeRandomRequest)->AssetResult<LargeRandomDraw>)->AssetResult<()>{
        let MineshaftCorridorSpec{has_rails,spider_corridor,spawner_placed,sections}=spec;
        if self.mineshaft_invalid(bounds,terrain)?{return Ok(());}
        let t=&self.assets.transforms;
        let [_wood_name,planks_name,fence_name]=kind.support_blocks();
        let cave=default_state(t,"minecraft:cave_air")?;
        let planks=default_state(t,planks_name)?;
        let cobweb=default_state(t,"minecraft:cobweb")?;
        let fence_west=state(t,fence_name,&[("west","true")])?;
        let fence_east=state(t,fence_name,&[("east","true")])?;
        let torch_south=state(t,"minecraft:wall_torch",&[("facing","south")])?;
        let torch_north=state(t,"minecraft:wall_torch",&[("facing","north")])?;
        let spawner_state=default_state(t,"minecraft:spawner")?;
        let max_z=i32::from(sections)*5-1;
        self.mineshaft_box([0,0,0],[2,1,max_z],cave,cave,kind,terrain)?;
        self.mineshaft_maybe_box(MineshaftBoxFill{chance:0.8,a:[0,2,0],b:[2,2,max_z],outer:cave,inner:cave,inside_only:false},kind,terrain,random)?;
        if spider_corridor{
            self.mineshaft_maybe_box(MineshaftBoxFill{chance:0.6,a:[0,0,0],b:[2,1,max_z],outer:cobweb,inner:cave,inside_only:true},kind,terrain,random)?;
        }
        let mut placed_spider=spawner_placed;
        for section in 0..i32::from(sections){
            let z=2+section*5;
            // placeSupport(0, 0, z, 2, 2, random)
            let mut supported=true;
            for sx in 0..=2{
                if block_meta(self.mineshaft_get_block([sx,3,z],terrain)?).is_air(){supported=false;break;}
            }
            if supported{
                self.mineshaft_box([0,0,z],[0,1,z],fence_west,cave,kind,terrain)?;
                self.mineshaft_box([2,0,z],[2,1,z],fence_east,cave,kind,terrain)?;
                if next_bounded(random,4)?==0{
                    self.mineshaft_box([0,2,z],[0,2,z],planks,cave,kind,terrain)?;
                    self.mineshaft_box([2,2,z],[2,2,z],planks,cave,kind,terrain)?;
                }else{
                    self.mineshaft_box([0,2,z],[2,2,z],planks,cave,kind,terrain)?;
                    if next_float(random)?<0.05{self.mineshaft_put([1,2,z-1],torch_south,kind,terrain)?;}
                    if next_float(random)?<0.05{self.mineshaft_put([1,2,z+1],torch_north,kind,terrain)?;}
                }
            }
            for (pos,chance) in [
                ([0,2,z-1],0.1f32),([2,2,z-1],0.1),([0,2,z+1],0.1),([2,2,z+1],0.1),
                ([0,2,z-2],0.05),([2,2,z-2],0.05),([0,2,z+2],0.05),([2,2,z+2],0.05),
            ]{
                if self.is_interior(pos,terrain)?&&next_float(random)?<chance&&self.mineshaft_has_sturdy_neighbours(pos,2,terrain)?{
                    self.mineshaft_put(pos,cobweb,kind,terrain)?;
                }
            }
            if next_bounded(random,100)?==0{self.mineshaft_create_chest([2,0,z-1],kind,terrain,random)?;}
            if next_bounded(random,100)?==0{self.mineshaft_create_chest([0,0,z+1],kind,terrain,random)?;}
            if spider_corridor&&!placed_spider{
                let zs=z-1+next_bounded(random,3)? as i32;
                let sp=self.absolute([1,0,zs])?;
                if self.clip.contains(sp)&&self.is_interior([1,0,zs],terrain)?{
                    placed_spider=true;
                    self.put_world(sp,spawner_state)?;
                    self.spawner(sp,"minecraft:cave_spider")?;
                }
            }
        }
        for x in 0..=2{for z in 0..=max_z{self.mineshaft_set_planks([x,-1,z],planks,terrain)?;}}
        self.mineshaft_double_support(0,-1,2,kind,terrain)?;
        if sections>1{self.mineshaft_double_support(0,-1,max_z-2,kind,terrain)?;}
        if has_rails{
            let rail=state(t,"minecraft:rail",&[("shape","north_south")])?;
            for z in 0..=max_z{
                let below=self.mineshaft_get_block([1,-1,z],terrain)?;
                if !block_meta(below).is_air()&&state_is_solid_render(below){
                    let chance=if self.is_interior([1,0,z],terrain)?{0.7f32}else{0.9f32};
                    if next_float(random)?<chance{self.mineshaft_put([1,0,z],rail,kind,terrain)?;}
                }
            }
        }
        Ok(())
    }
    fn mineshaft_crossing(&mut self,bounds:P1Box,kind:MineshaftType,two_floors:bool,
        terrain:&mut impl FnMut([i32;3])->AssetResult<LargeTerrainBlock>)->AssetResult<()>{
        if self.mineshaft_invalid(bounds,terrain)?{return Ok(());}
        let [_wood_name,planks_name,_fence_name]=kind.support_blocks();
        let cave=default_state(&self.assets.transforms,"minecraft:cave_air")?;
        let planks=default_state(&self.assets.transforms,planks_name)?;
        let lo=P1Box::min(&bounds);let hi=bounds.max_inclusive();
        if two_floors{
            self.mineshaft_box([lo[0]+1,lo[1],lo[2]],[hi[0]-1,lo[1]+2,hi[2]],cave,cave,kind,terrain)?;
            self.mineshaft_box([lo[0],lo[1],lo[2]+1],[hi[0],lo[1]+2,hi[2]-1],cave,cave,kind,terrain)?;
            self.mineshaft_box([lo[0]+1,hi[1]-2,lo[2]],[hi[0]-1,hi[1],hi[2]],cave,cave,kind,terrain)?;
            self.mineshaft_box([lo[0],hi[1]-2,lo[2]+1],[hi[0],hi[1],hi[2]-1],cave,cave,kind,terrain)?;
            self.mineshaft_box([lo[0]+1,lo[1]+3,lo[2]+1],[hi[0]-1,lo[1]+3,hi[2]-1],cave,cave,kind,terrain)?;
        }else{
            self.mineshaft_box([lo[0]+1,lo[1],lo[2]],[hi[0]-1,hi[1],hi[2]],cave,cave,kind,terrain)?;
            self.mineshaft_box([lo[0],lo[1],lo[2]+1],[hi[0],hi[1],hi[2]-1],cave,cave,kind,terrain)?;
        }
        for (px,pz) in [(lo[0]+1,lo[2]+1),(lo[0]+1,hi[2]-1),(hi[0]-1,lo[2]+1),(hi[0]-1,hi[2]-1)]{
            if !block_meta(self.mineshaft_get_block([px,add(hi[1],1)?,pz],terrain)?).is_air(){
                self.mineshaft_box([px,lo[1],pz],[px,hi[1],pz],planks,cave,kind,terrain)?;
            }
        }
        let floor_y=add(lo[1],-1)?;
        for x in lo[0]..=hi[0]{for z in lo[2]..=hi[2]{self.mineshaft_set_planks([x,floor_y,z],planks,terrain)?;}}
        Ok(())
    }
    fn monument_chunk_intersects(&self,x0:i32,z0:i32,x1:i32,z1:i32)->AssetResult<bool>{
        let a=self.absolute([x0,0,z0])?;let b=self.absolute([x1,0,z1])?;
        let min_x=a[0].min(b[0]);let max_x=a[0].max(b[0]);
        let min_z=a[2].min(b[2]);let max_z=a[2].max(b[2]);
        let clo=P1Box::min(&self.clip);let chi=self.clip.max_inclusive();
        Ok(clo[0]<=max_x&&chi[0]>=min_x&&clo[2]<=max_z&&chi[2]>=min_z)
    }
    fn monument_building(&mut self,bounds:P1Box,
        terrain:&mut impl FnMut([i32;3])->AssetResult<LargeTerrainBlock>,
        random:&mut impl FnMut(LargeRandomRequest)->AssetResult<LargeRandomDraw>)->AssetResult<()>{
        let t=&self.assets.transforms;
        let gray=default_state(t,"minecraft:prismarine")?;
        let light=default_state(t,"minecraft:prismarine_bricks")?;
        let black=default_state(t,"minecraft:dark_prismarine")?;
        let lamp=default_state(t,"minecraft:sea_lantern")?;
        let sea=self.assets.noise_settings.get("minecraft:overworld").ok_or_else(||fail("missing monument sea level settings"))?.sea_level;
        let top_y=sea.max(64)-P1Box::min(&bounds)[1];
        let mut ops=vec![CodeOp::WaterBox([0,0,0],[58,top_y,58])];
        // generateWing(false, 0) & generateWing(true, 33)
        for (mirrored,xoff) in [(false,0i32),(true,33i32)]{
            if self.monument_chunk_intersects(xoff,0,xoff+23,20)?{
                ops.push(CodeOp::Box([xoff,0,0],[xoff+24,0,20],gray,gray,false));
                ops.push(CodeOp::WaterBox([xoff,1,0],[xoff+24,10,20]));
                for i in 0..4{
                    ops.push(CodeOp::Box([xoff+i,i+1,i],[xoff+i,i+1,20],light,light,false));
                    ops.push(CodeOp::Box([xoff+i+7,i+5,i+7],[xoff+i+7,i+5,20],light,light,false));
                    ops.push(CodeOp::Box([xoff+17-i,i+5,i+7],[xoff+17-i,i+5,20],light,light,false));
                    ops.push(CodeOp::Box([xoff+24-i,i+1,i],[xoff+24-i,i+1,20],light,light,false));
                    ops.push(CodeOp::Box([xoff+i+1,i+1,i],[xoff+23-i,i+1,i],light,light,false));
                    ops.push(CodeOp::Box([xoff+i+8,i+5,i+7],[xoff+16-i,i+5,i+7],light,light,false));
                }
                ops.push(CodeOp::Box([xoff+4,4,4],[xoff+6,4,20],gray,gray,false));
                ops.push(CodeOp::Box([xoff+7,4,4],[xoff+17,4,6],gray,gray,false));
                ops.push(CodeOp::Box([xoff+18,4,4],[xoff+20,4,20],gray,gray,false));
                ops.push(CodeOp::Box([xoff+11,8,11],[xoff+13,8,20],gray,gray,false));
                for z in [12,15,18]{ops.push(CodeOp::Set([xoff+12,9,z],light));}
                let x_a=xoff+if mirrored{19}else{5};
                let x_b=xoff+if mirrored{5}else{19};
                let mut z=20;while z>=5{ops.push(CodeOp::Set([x_a,5,z],light));z-=3;}
                let mut z=19;while z>=7{ops.push(CodeOp::Set([x_b,5,z],light));z-=3;}
                for i in 0..4{
                    let dx=if mirrored{xoff+24-(17-i*3)}else{xoff+17-i*3};
                    ops.push(CodeOp::Set([dx,5,5],light));
                }
                ops.push(CodeOp::Set([x_b,5,5],light));
                ops.push(CodeOp::Box([xoff+11,1,12],[xoff+13,7,12],gray,gray,false));
                ops.push(CodeOp::Box([xoff+12,1,11],[xoff+12,7,13],gray,gray,false));
            }
        }
        // generateEntranceArchs
        if self.monument_chunk_intersects(22,5,35,17)?{
            ops.push(CodeOp::WaterBox([25,0,0],[32,8,20]));
            for i in 0..4{
                let z=5+i*4;
                ops.push(CodeOp::Box([24,2,z],[24,4,z],light,light,false));
                ops.push(CodeOp::Box([22,4,z],[23,4,z],light,light,false));
                ops.push(CodeOp::Set([25,5,z],light));
                ops.push(CodeOp::Set([26,6,z],light));
                ops.push(CodeOp::Set([26,5,z],lamp));
                ops.push(CodeOp::Box([33,2,z],[33,4,z],light,light,false));
                ops.push(CodeOp::Box([34,4,z],[35,4,z],light,light,false));
                ops.push(CodeOp::Set([32,5,z],light));
                ops.push(CodeOp::Set([31,6,z],light));
                ops.push(CodeOp::Set([31,5,z],lamp));
                ops.push(CodeOp::Box([27,6,z],[30,6,z],gray,gray,false));
            }
        }
        // generateEntranceWall
        if self.monument_chunk_intersects(15,20,42,21)?{
            ops.push(CodeOp::Box([15,0,21],[42,0,21],gray,gray,false));
            ops.push(CodeOp::WaterBox([26,1,21],[31,3,21]));
            for (a,b) in [([21,12,21],[36,12,21]),([17,11,21],[40,11,21]),([16,10,21],[41,10,21]),
                ([15,7,21],[42,9,21]),([16,6,21],[41,6,21]),([17,5,21],[40,5,21]),([21,4,21],[36,4,21]),
                ([22,3,21],[26,3,21]),([31,3,21],[35,3,21]),([23,2,21],[25,2,21]),([32,2,21],[34,2,21])]{
                ops.push(CodeOp::Box(a,b,gray,gray,false));
            }
            ops.push(CodeOp::Box([28,4,20],[29,4,21],light,light,false));
            for p in [[27,3,21],[30,3,21],[26,2,21],[31,2,21],[25,1,21],[32,1,21]]{ops.push(CodeOp::Set(p,light));}
            for i in 0..7{ops.push(CodeOp::Set([28-i,6+i,21],black));ops.push(CodeOp::Set([29+i,6+i,21],black));}
            for i in 0..4{ops.push(CodeOp::Set([28-i,9+i,21],black));ops.push(CodeOp::Set([29+i,9+i,21],black));}
            ops.push(CodeOp::Set([28,12,21],black));ops.push(CodeOp::Set([29,12,21],black));
            for i in 0..3{
                ops.push(CodeOp::Set([22-i*2,8,21],black));ops.push(CodeOp::Set([22-i*2,9,21],black));
                ops.push(CodeOp::Set([35+i*2,8,21],black));ops.push(CodeOp::Set([35+i*2,9,21],black));
            }
            for (a,b) in [([15,13,21],[42,15,21]),([15,1,21],[15,6,21]),([16,1,21],[16,5,21]),
                ([17,1,21],[20,4,21]),([21,1,21],[21,3,21]),([22,1,21],[22,2,21]),([23,1,21],[24,1,21]),
                ([42,1,21],[42,6,21]),([41,1,21],[41,5,21]),([37,1,21],[40,4,21]),([36,1,21],[36,3,21]),
                ([33,1,21],[34,1,21]),([35,1,21],[35,2,21])]{
                ops.push(CodeOp::WaterBox(a,b));
            }
        }
        // generateRoofPiece
        if self.monument_chunk_intersects(21,21,36,36)?{
            ops.push(CodeOp::Box([21,0,22],[36,0,36],gray,gray,false));
            ops.push(CodeOp::WaterBox([21,1,22],[36,23,36]));
            for i in 0..4{
                ops.push(CodeOp::Box([21+i,13+i,21+i],[36-i,13+i,21+i],light,light,false));
                ops.push(CodeOp::Box([21+i,13+i,36-i],[36-i,13+i,36-i],light,light,false));
                ops.push(CodeOp::Box([21+i,13+i,22+i],[21+i,13+i,35-i],light,light,false));
                ops.push(CodeOp::Box([36-i,13+i,22+i],[36-i,13+i,35-i],light,light,false));
            }
            ops.push(CodeOp::Box([25,16,25],[32,16,32],gray,gray,false));
            for (x,z) in [(25,25),(32,25),(25,32),(32,32)]{ops.push(CodeOp::Box([x,17,z],[x,19,z],light,light,false));}
            for (a,b,c) in [([26,20,26],[27,21,27],[27,20,27]),([26,20,31],[27,21,30],[27,20,30]),
                ([31,20,31],[30,21,30],[30,20,30]),([31,20,26],[30,21,27],[30,20,27])]{
                ops.push(CodeOp::Set(a,light));ops.push(CodeOp::Set(b,light));ops.push(CodeOp::Set(c,lamp));
            }
            ops.push(CodeOp::Box([28,21,27],[29,21,27],gray,gray,false));
            ops.push(CodeOp::Box([27,21,28],[27,21,29],gray,gray,false));
            ops.push(CodeOp::Box([28,21,30],[29,21,30],gray,gray,false));
            ops.push(CodeOp::Box([30,21,28],[30,21,29],gray,gray,false));
        }
        // generateLowerWall
        if self.monument_chunk_intersects(0,21,6,58)?{
            ops.push(CodeOp::Box([0,0,21],[6,0,57],gray,gray,false));
            ops.push(CodeOp::WaterBox([0,1,21],[6,7,57]));
            ops.push(CodeOp::Box([4,4,21],[6,4,53],gray,gray,false));
            for i in 0..4{ops.push(CodeOp::Box([i,i+1,21],[i,i+1,57-i],light,light,false));}
            let mut z=23;while z<53{ops.push(CodeOp::Set([5,5,z],light));z+=3;}
            ops.push(CodeOp::Set([5,5,52],light));
            for i in 0..4{ops.push(CodeOp::Box([i,i+1,21],[i,i+1,57-i],light,light,false));}
            ops.push(CodeOp::Box([4,1,52],[6,3,52],gray,gray,false));
            ops.push(CodeOp::Box([5,1,51],[5,3,53],gray,gray,false));
        }
        if self.monument_chunk_intersects(51,21,58,58)?{
            ops.push(CodeOp::Box([51,0,21],[57,0,57],gray,gray,false));
            ops.push(CodeOp::WaterBox([51,1,21],[57,7,57]));
            ops.push(CodeOp::Box([51,4,21],[53,4,53],gray,gray,false));
            for i in 0..4{ops.push(CodeOp::Box([57-i,i+1,21],[57-i,i+1,57-i],light,light,false));}
            let mut z=23;while z<53{ops.push(CodeOp::Set([52,5,z],light));z+=3;}
            ops.push(CodeOp::Set([52,5,52],light));
            ops.push(CodeOp::Box([51,1,52],[53,3,52],gray,gray,false));
            ops.push(CodeOp::Box([52,1,51],[52,3,53],gray,gray,false));
        }
        if self.monument_chunk_intersects(0,51,57,57)?{
            ops.push(CodeOp::Box([7,0,51],[50,0,57],gray,gray,false));
            ops.push(CodeOp::WaterBox([7,1,51],[50,10,57]));
            for i in 0..4{ops.push(CodeOp::Box([i+1,i+1,57-i],[56-i,i+1,57-i],light,light,false));}
        }
        // generateMiddleWall
        if self.monument_chunk_intersects(7,21,13,50)?{
            ops.push(CodeOp::Box([7,0,21],[13,0,50],gray,gray,false));
            ops.push(CodeOp::WaterBox([7,1,21],[13,10,50]));
            ops.push(CodeOp::Box([11,8,21],[13,8,53],gray,gray,false));
            for i in 0..4{ops.push(CodeOp::Box([i+7,i+5,21],[i+7,i+5,54],light,light,false));}
            let mut z=21;while z<=45{ops.push(CodeOp::Set([12,9,z],light));z+=3;}
        }
        if self.monument_chunk_intersects(44,21,50,54)?{
            ops.push(CodeOp::Box([44,0,21],[50,0,50],gray,gray,false));
            ops.push(CodeOp::WaterBox([44,1,21],[50,10,50]));
            ops.push(CodeOp::Box([44,8,21],[46,8,53],gray,gray,false));
            for i in 0..4{ops.push(CodeOp::Box([50-i,i+5,21],[50-i,i+5,54],light,light,false));}
            let mut z=21;while z<=45{ops.push(CodeOp::Set([45,9,z],light));z+=3;}
        }
        if self.monument_chunk_intersects(8,44,49,54)?{
            ops.push(CodeOp::Box([14,0,44],[43,0,50],gray,gray,false));
            ops.push(CodeOp::WaterBox([14,1,44],[43,10,50]));
            let mut x=12;
            while x<=45{
                ops.push(CodeOp::Set([x,9,45],light));ops.push(CodeOp::Set([x,9,52],light));
                if matches!(x,12|18|24|33|39|45){
                    for (y,z) in [(9,47),(9,50),(10,45),(10,46),(10,51),(10,52),(11,47),(11,50),(12,48),(12,49)]{
                        ops.push(CodeOp::Set([x,y,z],light));
                    }
                }
                x+=3;
            }
            for i in 0..3{ops.push(CodeOp::Box([8+i,5+i,54],[49-i,5+i,54],gray,gray,false));}
            ops.push(CodeOp::Box([11,8,54],[46,8,54],light,light,false));
            ops.push(CodeOp::Box([14,8,44],[43,8,53],gray,gray,false));
        }
        // generateUpperWall
        if self.monument_chunk_intersects(14,21,20,43)?{
            ops.push(CodeOp::Box([14,0,21],[20,0,43],gray,gray,false));
            ops.push(CodeOp::WaterBox([14,1,22],[20,14,43]));
            ops.push(CodeOp::Box([18,12,22],[20,12,39],gray,gray,false));
            ops.push(CodeOp::Box([18,12,21],[20,12,21],light,light,false));
            for i in 0..4{ops.push(CodeOp::Box([i+14,i+9,21],[i+14,i+9,43-i],light,light,false));}
            let mut z=23;while z<=39{ops.push(CodeOp::Set([19,13,z],light));z+=3;}
        }
        if self.monument_chunk_intersects(37,21,43,43)?{
            ops.push(CodeOp::Box([37,0,21],[43,0,43],gray,gray,false));
            ops.push(CodeOp::WaterBox([37,1,22],[43,14,43]));
            ops.push(CodeOp::Box([37,12,22],[39,12,39],gray,gray,false));
            ops.push(CodeOp::Box([37,12,21],[39,12,21],light,light,false));
            for i in 0..4{ops.push(CodeOp::Box([43-i,i+9,21],[43-i,i+9,43-i],light,light,false));}
            let mut z=23;while z<=39{ops.push(CodeOp::Set([38,13,z],light));z+=3;}
        }
        if self.monument_chunk_intersects(15,37,42,43)?{
            ops.push(CodeOp::Box([21,0,37],[36,0,43],gray,gray,false));
            ops.push(CodeOp::WaterBox([21,1,37],[36,14,43]));
            ops.push(CodeOp::Box([21,12,37],[36,12,39],gray,gray,false));
            for i in 0..4{ops.push(CodeOp::Box([15+i,i+9,43-i],[42-i,i+9,43-i],light,light,false));}
            let mut x=21;while x<=36{ops.push(CodeOp::Set([x,13,38],light));x+=3;}
        }
        // Perimeter 4x4 pillars with fillColumnDown
        for gx in 0..7{
            let mut gz=0;
            while gz<7{
                if gz==0&&gx==3{gz=6;}
                let bx=gx*9;let bz=gz*9;
                for dx in 0..4{for dz in 0..4{
                    ops.push(CodeOp::Set([bx+dx,0,bz+dz],light));
                    ops.push(CodeOp::Support([bx+dx,-1,bz+dz],light));
                }}
                gz+=if gx==0||gx==6{1}else{6};
            }
        }
        // 5-ring outer water clearing moat
        for i in 0..5{
            ops.push(CodeOp::WaterBox([-1-i,i*2,-1-i],[-1-i,23,58+i]));
            ops.push(CodeOp::WaterBox([58+i,i*2,-1-i],[58+i,23,58+i]));
            ops.push(CodeOp::WaterBox([-i,i*2,-1-i],[57+i,23,-1-i]));
            ops.push(CodeOp::WaterBox([-i,i*2,58+i],[57+i,23,58+i]));
        }
        self.run(ops,false,false,terrain,random)
    }
    fn monument_fitted(&mut self,spec:MonumentFittedSpec,
        terrain:&mut impl FnMut([i32;3])->AssetResult<LargeTerrainBlock>,
        random:&mut impl FnMut(LargeRandomRequest)->AssetResult<LargeRandomDraw>)->AssetResult<()>{
        let t=&self.assets.transforms;
        let gray=default_state(t,"minecraft:prismarine")?;
        let light=default_state(t,"minecraft:prismarine_bricks")?;
        let black=default_state(t,"minecraft:dark_prismarine")?;
        let lamp=default_state(t,"minecraft:sea_lantern")?;
        let wet_sponge=default_state(t,"minecraft:wet_sponge")?;
        let mut ops=Vec::new();
        let default_floor=|ops:&mut Vec<CodeOp>,x0:i32,z0:i32,down_open:bool|{
            if down_open{
                ops.push(CodeOp::Box([x0,0,z0],[x0+2,0,z0+7],gray,gray,false));
                ops.push(CodeOp::Box([x0+5,0,z0],[x0+7,0,z0+7],gray,gray,false));
                ops.push(CodeOp::Box([x0+3,0,z0],[x0+4,0,z0+2],gray,gray,false));
                ops.push(CodeOp::Box([x0+3,0,z0+5],[x0+4,0,z0+7],gray,gray,false));
                ops.push(CodeOp::Box([x0+3,0,z0+2],[x0+4,0,z0+2],light,light,false));
                ops.push(CodeOp::Box([x0+3,0,z0+5],[x0+4,0,z0+5],light,light,false));
                ops.push(CodeOp::Box([x0+2,0,z0+3],[x0+2,0,z0+4],light,light,false));
                ops.push(CodeOp::Box([x0+5,0,z0+3],[x0+5,0,z0+4],light,light,false));
            }else{
                ops.push(CodeOp::Box([x0,0,z0],[x0+7,0,z0+7],gray,gray,false));
            }
        };
        match spec{
            MonumentFittedSpec::Entry(cell)=>{
                for (a,b) in [([0,3,0],[2,3,7]),([5,3,0],[7,3,7]),([0,2,0],[1,2,7]),([6,2,0],[7,2,7]),
                    ([0,1,0],[0,1,7]),([7,1,0],[7,1,7]),([0,1,7],[7,3,7]),([1,1,0],[2,3,0]),([5,1,0],[6,3,0])]{
                    ops.push(CodeOp::Box(a,b,light,light,false));
                }
                if cell.openings[MNORTH]{ops.push(CodeOp::WaterBox([3,1,7],[4,2,7]));}
                if cell.openings[MWEST]{ops.push(CodeOp::WaterBox([0,1,3],[1,2,4]));}
                if cell.openings[MEAST]{ops.push(CodeOp::WaterBox([6,1,3],[7,2,4]));}
            }
            MonumentFittedSpec::Simple{cell,main_design}=>{
                if cell.index/25>0{default_floor(&mut ops,0,0,cell.openings[MDOWN]);}
                if !cell.has_up_connection{ops.push(CodeOp::FillOnly([1,4,1],[6,4,6],gray));}
                let center_pillar=main_design!=0&&next_boolean(random)?&&!cell.openings[MDOWN]&&!cell.openings[MUP]&&cell.count_openings()>1;
                if main_design==0{
                    for (a,b,id) in [
                        ([0,1,0],[2,1,2],light),([0,3,0],[2,3,2],light),([0,2,0],[0,2,2],gray),([1,2,0],[2,2,0],gray),
                        ([5,1,0],[7,1,2],light),([5,3,0],[7,3,2],light),([7,2,0],[7,2,2],gray),([5,2,0],[6,2,0],gray),
                        ([0,1,5],[2,1,7],light),([0,3,5],[2,3,7],light),([0,2,5],[0,2,7],gray),([1,2,7],[2,2,7],gray),
                        ([5,1,5],[7,1,7],light),([5,3,5],[7,3,7],light),([7,2,5],[7,2,7],gray),([5,2,7],[6,2,7],gray),
                    ]{ops.push(CodeOp::Box(a,b,id,id,false));}
                    for p in [[1,2,1],[6,2,1],[1,2,6],[6,2,6]]{ops.push(CodeOp::Set(p,lamp));}
                    if cell.openings[MSOUTH]{ops.push(CodeOp::Box([3,3,0],[4,3,0],light,light,false));}
                    else{ops.push(CodeOp::Box([3,3,0],[4,3,1],light,light,false));ops.push(CodeOp::Box([3,2,0],[4,2,0],gray,gray,false));ops.push(CodeOp::Box([3,1,0],[4,1,1],light,light,false));}
                    if cell.openings[MNORTH]{ops.push(CodeOp::Box([3,3,7],[4,3,7],light,light,false));}
                    else{ops.push(CodeOp::Box([3,3,6],[4,3,7],light,light,false));ops.push(CodeOp::Box([3,2,7],[4,2,7],gray,gray,false));ops.push(CodeOp::Box([3,1,6],[4,1,7],light,light,false));}
                    if cell.openings[MWEST]{ops.push(CodeOp::Box([0,3,3],[0,3,4],light,light,false));}
                    else{ops.push(CodeOp::Box([0,3,3],[1,3,4],light,light,false));ops.push(CodeOp::Box([0,2,3],[0,2,4],gray,gray,false));ops.push(CodeOp::Box([0,1,3],[1,1,4],light,light,false));}
                    if cell.openings[MEAST]{ops.push(CodeOp::Box([7,3,3],[7,3,4],light,light,false));}
                    else{ops.push(CodeOp::Box([6,3,3],[7,3,4],light,light,false));ops.push(CodeOp::Box([7,2,3],[7,2,4],gray,gray,false));ops.push(CodeOp::Box([6,1,3],[7,1,4],light,light,false));}
                }else if main_design==1{
                    for (x,z) in [(2,2),(2,5),(5,5),(5,2)]{ops.push(CodeOp::Box([x,1,z],[x,3,z],light,light,false));}
                    for (x,z) in [(2,2),(2,5),(5,5),(5,2)]{ops.push(CodeOp::Set([x,2,z],lamp));}
                    for (a,b) in [([0,1,0],[1,3,0]),([0,1,1],[0,3,1]),([0,1,7],[1,3,7]),([0,1,6],[0,3,6]),
                        ([6,1,7],[7,3,7]),([7,1,6],[7,3,6]),([6,1,0],[7,3,0]),([7,1,1],[7,3,1])]{
                        ops.push(CodeOp::Box(a,b,light,light,false));
                    }
                    for p in [[1,2,0],[0,2,1],[1,2,7],[0,2,6],[6,2,7],[7,2,6],[6,2,0],[7,2,1]]{ops.push(CodeOp::Set(p,gray));}
                    if !cell.openings[MSOUTH]{ops.push(CodeOp::Box([1,3,0],[6,3,0],light,light,false));ops.push(CodeOp::Box([1,2,0],[6,2,0],gray,gray,false));ops.push(CodeOp::Box([1,1,0],[6,1,0],light,light,false));}
                    if !cell.openings[MNORTH]{ops.push(CodeOp::Box([1,3,7],[6,3,7],light,light,false));ops.push(CodeOp::Box([1,2,7],[6,2,7],gray,gray,false));ops.push(CodeOp::Box([1,1,7],[6,1,7],light,light,false));}
                    if !cell.openings[MWEST]{ops.push(CodeOp::Box([0,3,1],[0,3,6],light,light,false));ops.push(CodeOp::Box([0,2,1],[0,2,6],gray,gray,false));ops.push(CodeOp::Box([0,1,1],[0,1,6],light,light,false));}
                    if !cell.openings[MEAST]{ops.push(CodeOp::Box([7,3,1],[7,3,6],light,light,false));ops.push(CodeOp::Box([7,2,1],[7,2,6],gray,gray,false));ops.push(CodeOp::Box([7,1,1],[7,1,6],light,light,false));}
                }else if main_design==2{
                    for (y,id) in [(1,light),(2,black),(3,light)]{
                        ops.push(CodeOp::Box([0,y,0],[0,y,7],id,id,false));ops.push(CodeOp::Box([7,y,0],[7,y,7],id,id,false));
                        ops.push(CodeOp::Box([1,y,0],[6,y,0],id,id,false));ops.push(CodeOp::Box([1,y,7],[6,y,7],id,id,false));
                    }
                    for (a,b) in [([0,1,3],[0,2,4]),([7,1,3],[7,2,4]),([3,1,0],[4,2,0]),([3,1,7],[4,2,7])]{
                        ops.push(CodeOp::Box(a,b,black,black,false));
                    }
                    if cell.openings[MSOUTH]{ops.push(CodeOp::WaterBox([3,1,0],[4,2,0]));}
                    if cell.openings[MNORTH]{ops.push(CodeOp::WaterBox([3,1,7],[4,2,7]));}
                    if cell.openings[MWEST]{ops.push(CodeOp::WaterBox([0,1,3],[0,2,4]));}
                    if cell.openings[MEAST]{ops.push(CodeOp::WaterBox([7,1,3],[7,2,4]));}
                }
                if center_pillar{
                    ops.push(CodeOp::Box([3,1,3],[4,1,4],light,light,false));
                    ops.push(CodeOp::Box([3,2,3],[4,2,4],gray,gray,false));
                    ops.push(CodeOp::Box([3,3,3],[4,3,4],light,light,false));
                }
            }
            MonumentFittedSpec::SimpleTop(cell)=>{
                if cell.index/25>0{default_floor(&mut ops,0,0,cell.openings[MDOWN]);}
                if !cell.has_up_connection{ops.push(CodeOp::FillOnly([1,4,1],[6,4,6],gray));}
                for x in 1..=6{for z in 1..=6{
                    if next_bounded(random,3)?!=0{
                        let y0=2+if next_bounded(random,4)?==0{0}else{1};
                        ops.push(CodeOp::Box([x,y0,z],[x,3,z],wet_sponge,wet_sponge,false));
                    }
                }}
                for (y,id) in [(1,light),(2,black),(3,light)]{
                    ops.push(CodeOp::Box([0,y,0],[0,y,7],id,id,false));ops.push(CodeOp::Box([7,y,0],[7,y,7],id,id,false));
                    ops.push(CodeOp::Box([1,y,0],[6,y,0],id,id,false));ops.push(CodeOp::Box([1,y,7],[6,y,7],id,id,false));
                }
                for (a,b) in [([0,1,3],[0,2,4]),([7,1,3],[7,2,4]),([3,1,0],[4,2,0]),([3,1,7],[4,2,7])]{
                    ops.push(CodeOp::Box(a,b,black,black,false));
                }
                if cell.openings[MSOUTH]{ops.push(CodeOp::WaterBox([3,1,0],[4,2,0]));}
            }
            MonumentFittedSpec::DoubleX{base,east}=>{
                if base.index/25>0{
                    default_floor(&mut ops,8,0,east.openings[MDOWN]);
                    default_floor(&mut ops,0,0,base.openings[MDOWN]);
                }
                if !base.has_up_connection{ops.push(CodeOp::FillOnly([1,4,1],[7,4,6],gray));}
                if !east.has_up_connection{ops.push(CodeOp::FillOnly([8,4,1],[14,4,6],gray));}
                for (y,id) in [(3,light),(2,gray),(1,light)]{
                    ops.push(CodeOp::Box([0,y,0],[0,y,7],id,id,false));ops.push(CodeOp::Box([15,y,0],[15,y,7],id,id,false));
                    ops.push(CodeOp::Box([1,y,0],[15,y,0],id,id,false));ops.push(CodeOp::Box([1,y,7],[14,y,7],id,id,false));
                }
                ops.push(CodeOp::Box([5,1,0],[10,1,4],light,light,false));
                ops.push(CodeOp::Box([6,2,0],[9,2,3],gray,gray,false));
                ops.push(CodeOp::Box([5,3,0],[10,3,4],light,light,false));
                ops.push(CodeOp::Set([6,2,3],lamp));ops.push(CodeOp::Set([9,2,3],lamp));
                if base.openings[MSOUTH]{ops.push(CodeOp::WaterBox([3,1,0],[4,2,0]));}
                if base.openings[MNORTH]{ops.push(CodeOp::WaterBox([3,1,7],[4,2,7]));}
                if base.openings[MWEST]{ops.push(CodeOp::WaterBox([0,1,3],[0,2,4]));}
                if east.openings[MSOUTH]{ops.push(CodeOp::WaterBox([11,1,0],[12,2,0]));}
                if east.openings[MNORTH]{ops.push(CodeOp::WaterBox([11,1,7],[12,2,7]));}
                if east.openings[MEAST]{ops.push(CodeOp::WaterBox([15,1,3],[15,2,4]));}
            }
            MonumentFittedSpec::DoubleY{base,up}=>{
                if base.index/25>0{default_floor(&mut ops,0,0,base.openings[MDOWN]);}
                if !up.has_up_connection{ops.push(CodeOp::FillOnly([1,8,1],[6,8,6],gray));}
                for (a,b) in [([0,4,0],[0,4,7]),([7,4,0],[7,4,7]),([1,4,0],[6,4,0]),([1,4,7],[6,4,7]),
                    ([2,4,1],[2,4,2]),([1,4,2],[1,4,2]),([5,4,1],[5,4,2]),([6,4,2],[6,4,2]),
                    ([2,4,5],[2,4,6]),([1,4,5],[1,4,5]),([5,4,5],[5,4,6]),([6,4,5],[6,4,5])]{
                    ops.push(CodeOp::Box(a,b,light,light,false));
                }
                for (y0,c) in [(1,base),(5,up)]{
                    for (z,dir) in [(0,MSOUTH),(7,MNORTH)]{
                        if c.openings[dir]{
                            ops.push(CodeOp::Box([2,y0,z],[2,y0+2,z],light,light,false));
                            ops.push(CodeOp::Box([5,y0,z],[5,y0+2,z],light,light,false));
                            ops.push(CodeOp::Box([3,y0+2,z],[4,y0+2,z],light,light,false));
                        }else{
                            ops.push(CodeOp::Box([0,y0,z],[7,y0+2,z],light,light,false));
                            ops.push(CodeOp::Box([0,y0+1,z],[7,y0+1,z],gray,gray,false));
                        }
                    }
                    for (x,dir) in [(0,MWEST),(7,MEAST)]{
                        if c.openings[dir]{
                            ops.push(CodeOp::Box([x,y0,2],[x,y0+2,2],light,light,false));
                            ops.push(CodeOp::Box([x,y0,5],[x,y0+2,5],light,light,false));
                            ops.push(CodeOp::Box([x,y0+2,3],[x,y0+2,4],light,light,false));
                        }else{
                            ops.push(CodeOp::Box([x,y0,0],[x,y0+2,7],light,light,false));
                            ops.push(CodeOp::Box([x,y0+1,0],[x,y0+1,7],gray,gray,false));
                        }
                    }
                }
            }
            MonumentFittedSpec::DoubleZ{base,north}=>{
                if base.index/25>0{
                    default_floor(&mut ops,0,8,north.openings[MDOWN]);
                    default_floor(&mut ops,0,0,base.openings[MDOWN]);
                }
                if !base.has_up_connection{ops.push(CodeOp::FillOnly([1,4,1],[6,4,7],gray));}
                if !north.has_up_connection{ops.push(CodeOp::FillOnly([1,4,8],[6,4,14],gray));}
                for (y,id) in [(3,light),(2,gray),(1,light)]{
                    ops.push(CodeOp::Box([0,y,0],[0,y,15],id,id,false));ops.push(CodeOp::Box([7,y,0],[7,y,15],id,id,false));
                    ops.push(CodeOp::Box([1,y,0],[7,y,0],id,id,false));ops.push(CodeOp::Box([1,y,15],[6,y,15],id,id,false));
                }
                for (a,b) in [([1,1,1],[1,1,2]),([6,1,1],[6,1,2]),([1,3,1],[1,3,2]),([6,3,1],[6,3,2]),
                    ([1,1,13],[1,1,14]),([6,1,13],[6,1,14]),([1,3,13],[1,3,14]),([6,3,13],[6,3,14]),
                    ([2,1,6],[2,3,6]),([5,1,6],[5,3,6]),([2,1,9],[2,3,9]),([5,1,9],[5,3,9]),
                    ([3,2,6],[4,2,6]),([3,2,9],[4,2,9]),([2,2,7],[2,2,8]),([5,2,7],[5,2,8])]{
                    ops.push(CodeOp::Box(a,b,light,light,false));
                }
                for p in [[2,2,5],[5,2,5],[2,2,10],[5,2,10]]{ops.push(CodeOp::Set(p,lamp));}
                for p in [[2,3,5],[5,3,5],[2,3,10],[5,3,10]]{ops.push(CodeOp::Set(p,light));}
                if base.openings[MSOUTH]{ops.push(CodeOp::WaterBox([3,1,0],[4,2,0]));}
                if base.openings[MEAST]{ops.push(CodeOp::WaterBox([7,1,3],[7,2,4]));}
                if base.openings[MWEST]{ops.push(CodeOp::WaterBox([0,1,3],[0,2,4]));}
                if north.openings[MNORTH]{ops.push(CodeOp::WaterBox([3,1,15],[4,2,15]));}
                if north.openings[MWEST]{ops.push(CodeOp::WaterBox([0,1,11],[0,2,12]));}
                if north.openings[MEAST]{ops.push(CodeOp::WaterBox([7,1,11],[7,2,12]));}
            }
            MonumentFittedSpec::DoubleXY{base,east,up,east_up}=>{
                if base.index/25>0{
                    default_floor(&mut ops,8,0,east.openings[MDOWN]);
                    default_floor(&mut ops,0,0,base.openings[MDOWN]);
                }
                if !up.has_up_connection{ops.push(CodeOp::FillOnly([1,8,1],[7,8,6],gray));}
                if !east_up.has_up_connection{ops.push(CodeOp::FillOnly([8,8,1],[14,8,6],gray));}
                for y in 1..=7{
                    let id=if y==2||y==6{gray}else{light};
                    ops.push(CodeOp::Box([0,y,0],[0,y,7],id,id,false));ops.push(CodeOp::Box([15,y,0],[15,y,7],id,id,false));
                    ops.push(CodeOp::Box([1,y,0],[15,y,0],id,id,false));ops.push(CodeOp::Box([1,y,7],[14,y,7],id,id,false));
                }
                for (a,b) in [([2,1,3],[2,7,4]),([3,1,2],[4,7,2]),([3,1,5],[4,7,5]),([13,1,3],[13,7,4]),
                    ([11,1,2],[12,7,2]),([11,1,5],[12,7,5]),([5,1,3],[5,3,4]),([10,1,3],[10,3,4]),
                    ([5,7,2],[10,7,5]),([5,5,2],[5,7,2]),([10,5,2],[10,7,2]),([5,5,5],[5,7,5]),([10,5,5],[10,7,5])]{
                    ops.push(CodeOp::Box(a,b,light,light,false));
                }
                for p in [[6,6,2],[9,6,2],[6,6,5],[9,6,5]]{ops.push(CodeOp::Set(p,light));}
                ops.push(CodeOp::Box([5,4,3],[6,4,4],light,light,false));
                ops.push(CodeOp::Box([9,4,3],[10,4,4],light,light,false));
                for p in [[5,4,2],[5,4,5],[10,4,2],[10,4,5]]{ops.push(CodeOp::Set(p,lamp));}
                if base.openings[MSOUTH]{ops.push(CodeOp::WaterBox([3,1,0],[4,2,0]));}
                if base.openings[MNORTH]{ops.push(CodeOp::WaterBox([3,1,7],[4,2,7]));}
                if base.openings[MWEST]{ops.push(CodeOp::WaterBox([0,1,3],[0,2,4]));}
                if east.openings[MSOUTH]{ops.push(CodeOp::WaterBox([11,1,0],[12,2,0]));}
                if east.openings[MNORTH]{ops.push(CodeOp::WaterBox([11,1,7],[12,2,7]));}
                if east.openings[MEAST]{ops.push(CodeOp::WaterBox([15,1,3],[15,2,4]));}
                if up.openings[MSOUTH]{ops.push(CodeOp::WaterBox([3,5,0],[4,6,0]));}
                if up.openings[MNORTH]{ops.push(CodeOp::WaterBox([3,5,7],[4,6,7]));}
                if up.openings[MWEST]{ops.push(CodeOp::WaterBox([0,5,3],[0,6,4]));}
                if east_up.openings[MSOUTH]{ops.push(CodeOp::WaterBox([11,5,0],[12,6,0]));}
                if east_up.openings[MNORTH]{ops.push(CodeOp::WaterBox([11,5,7],[12,6,7]));}
                if east_up.openings[MEAST]{ops.push(CodeOp::WaterBox([15,5,3],[15,6,4]));}
            }
            MonumentFittedSpec::DoubleYZ{base,north,up,north_up}=>{
                if base.index/25>0{
                    default_floor(&mut ops,0,8,north.openings[MDOWN]);
                    default_floor(&mut ops,0,0,base.openings[MDOWN]);
                }
                if !up.has_up_connection{ops.push(CodeOp::FillOnly([1,8,1],[6,8,7],gray));}
                if !north_up.has_up_connection{ops.push(CodeOp::FillOnly([1,8,8],[6,8,14],gray));}
                for y in 1..=7{
                    let id=if y==2||y==6{gray}else{light};
                    ops.push(CodeOp::Box([0,y,0],[0,y,15],id,id,false));ops.push(CodeOp::Box([7,y,0],[7,y,15],id,id,false));
                    ops.push(CodeOp::Box([1,y,0],[6,y,0],id,id,false));ops.push(CodeOp::Box([1,y,15],[6,y,15],id,id,false));
                }
                for y in 1..=7{
                    let id=if y==2||y==6{lamp}else{black};
                    ops.push(CodeOp::Box([3,y,7],[4,y,8],id,id,false));
                }
                if base.openings[MSOUTH]{ops.push(CodeOp::WaterBox([3,1,0],[4,2,0]));}
                if base.openings[MEAST]{ops.push(CodeOp::WaterBox([7,1,3],[7,2,4]));}
                if base.openings[MWEST]{ops.push(CodeOp::WaterBox([0,1,3],[0,2,4]));}
                if north.openings[MNORTH]{ops.push(CodeOp::WaterBox([3,1,15],[4,2,15]));}
                if north.openings[MWEST]{ops.push(CodeOp::WaterBox([0,1,11],[0,2,12]));}
                if north.openings[MEAST]{ops.push(CodeOp::WaterBox([7,1,11],[7,2,12]));}
                if up.openings[MSOUTH]{ops.push(CodeOp::WaterBox([3,5,0],[4,6,0]));}
                if up.openings[MEAST]{
                    ops.push(CodeOp::WaterBox([7,5,3],[7,6,4]));
                    ops.push(CodeOp::Box([5,4,2],[6,4,5],light,light,false));
                    ops.push(CodeOp::Box([6,1,2],[6,3,2],light,light,false));
                    ops.push(CodeOp::Box([6,1,5],[6,3,5],light,light,false));
                }
                if up.openings[MWEST]{
                    ops.push(CodeOp::WaterBox([0,5,3],[0,6,4]));
                    ops.push(CodeOp::Box([1,4,2],[2,4,5],light,light,false));
                    ops.push(CodeOp::Box([1,1,2],[1,3,2],light,light,false));
                    ops.push(CodeOp::Box([1,1,5],[1,3,5],light,light,false));
                }
                if north_up.openings[MNORTH]{ops.push(CodeOp::WaterBox([3,5,15],[4,6,15]));}
                if north_up.openings[MWEST]{
                    ops.push(CodeOp::WaterBox([0,5,11],[0,6,12]));
                    ops.push(CodeOp::Box([1,4,10],[2,4,13],light,light,false));
                    ops.push(CodeOp::Box([1,1,10],[1,3,10],light,light,false));
                    ops.push(CodeOp::Box([1,1,13],[1,3,13],light,light,false));
                }
                if north_up.openings[MEAST]{
                    ops.push(CodeOp::WaterBox([7,5,11],[7,6,12]));
                    ops.push(CodeOp::Box([5,4,10],[6,4,13],light,light,false));
                    ops.push(CodeOp::Box([6,1,10],[6,3,10],light,light,false));
                    ops.push(CodeOp::Box([6,1,13],[6,3,13],light,light,false));
                }
            }
        }
        self.run(ops,false,false,terrain,random)
    }
}
fn state_is_face_sturdy(state_id:u32,face:SturdyFace263,support:SturdySupport263)->bool{
    official_block_physics_26_3(state_id).is_some_and(|p|(p.sturdy_mask_in_empty_context(support)&(1<<(face as u8)))!=0)
}
fn state_is_solid_render(state_id:u32)->bool{
    official_26_3::official_block_props_26_3(state_id as usize).is_some_and(|p|p.is_solid_render())
}
fn is_replaceable_by_structures(name:&str,liquid:bool)->bool{
    liquid||matches!(name,"minecraft:air"|"minecraft:cave_air"|"minecraft:void_air"
        |"minecraft:glow_lichen"|"minecraft:seagrass"|"minecraft:tall_seagrass")
}
fn is_falling_block(name:&str)->bool{
    matches!(name,"minecraft:sand"|"minecraft:red_sand"|"minecraft:gravel"
        |"minecraft:anvil"|"minecraft:chipped_anvil"|"minecraft:damaged_anvil"|"minecraft:dragon_egg"
        |"minecraft:white_concrete_powder"|"minecraft:orange_concrete_powder"|"minecraft:magenta_concrete_powder"
        |"minecraft:light_blue_concrete_powder"|"minecraft:yellow_concrete_powder"|"minecraft:lime_concrete_powder"
        |"minecraft:pink_concrete_powder"|"minecraft:gray_concrete_powder"|"minecraft:light_gray_concrete_powder"
        |"minecraft:cyan_concrete_powder"|"minecraft:purple_concrete_powder"|"minecraft:blue_concrete_powder"
        |"minecraft:brown_concrete_powder"|"minecraft:green_concrete_powder"|"minecraft:red_concrete_powder"
        |"minecraft:black_concrete_powder")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};
    use std::sync::OnceLock;

    fn resolve_generated_dir() -> PathBuf {
        if let Ok(raw_reports) = std::env::var("ARROW_REPORTS_DIR") {
            let reports_path = PathBuf::from(raw_reports);
            if let Some(parent) = reports_path.parent() {
                if parent.join("server.jar").is_file()
                    && parent.join("reports/blocks.json").is_file()
                {
                    return parent.to_path_buf();
                }
            }
        }
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .expect("arrow-world crate must live two levels below workspace root")
            .to_path_buf();
        let direct = root.join("generated");
        if direct.join("server.jar").is_file() && direct.join("reports/blocks.json").is_file() {
            return direct;
        }
        let dot_git = root.join(".git");
        if dot_git.is_file() {
            if let Ok(text) = std::fs::read_to_string(&dot_git) {
                if let Some(raw) = text.trim().strip_prefix("gitdir:") {
                    let raw_path = PathBuf::from(raw.trim());
                    let gitdir = if raw_path.is_absolute() {
                        raw_path
                    } else {
                        root.join(raw_path)
                    };
                    if let Some(main_root) = gitdir
                        .parent()
                        .and_then(Path::parent)
                        .and_then(Path::parent)
                    {
                        let cand = main_root.join("generated");
                        if cand.join("server.jar").is_file()
                            && cand.join("reports/blocks.json").is_file()
                        {
                            return cand;
                        }
                    }
                    if let Ok(common_raw) = std::fs::read_to_string(gitdir.join("commondir")) {
                        let common_path = gitdir.join(common_raw.trim());
                        if let Some(main_root) = common_path.parent() {
                            let cand = main_root.join("generated");
                            if cand.join("server.jar").is_file()
                                && cand.join("reports/blocks.json").is_file()
                            {
                                return cand;
                            }
                        }
                    }
                }
            }
        }
        panic!(
            "pinned MC 26.3 generated/server.jar and generated/reports/blocks.json not found from {}",
            root.display()
        );
    }

    fn pinned_assets() -> &'static WorldgenAssets {
        assert!(
            arrow_protocol::generated::REPORTS_REGISTRIES_LOADED,
            "pinned MC 26.3 reports registries must be compiled into arrow-protocol"
        );
        static ASSETS: OnceLock<WorldgenAssets> = OnceLock::new();
        ASSETS.get_or_init(|| {
            let gen_dir = resolve_generated_dir();
            WorldgenAssets::load(&gen_dir.join("server.jar"), &gen_dir.join("reports"))
                .expect("pinned MC 26.3 WorldgenAssets must load cleanly")
        })
    }

    fn state_id_of(assets: &WorldgenAssets, name: &str) -> u32 {
        default_state(&assets.transforms, name).expect("official MC 26.3 block must exist")
    }

    fn block_name_of<'a>(assets: &'a WorldgenAssets, state_id: u32) -> &'a str {
        assets
            .transforms
            .describe(state_id)
            .expect("written block state must resolve in MC 26.3 transforms")
            .name
            .as_str()
    }

    fn solid_terrain(
        state_id: u32,
        liquid: bool,
        biome: Option<&str>,
        ocean_floor_wg: Option<i32>,
    ) -> LargeTerrainBlock {
        LargeTerrainBlock {
            state_id,
            liquid,
            biome: biome.map(str::to_owned),
            ocean_floor_wg,
        }
    }

    fn chunk_range_for_box(b: P1Box) -> (i32, i32, i32, i32) {
        let lo = P1Box::min(&b);
        let hi = b.max_inclusive();
        (
            lo[0].div_euclid(16),
            hi[0].div_euclid(16),
            lo[2].div_euclid(16),
            hi[2].div_euclid(16),
        )
    }

    #[test]
    fn legacy_worldgen_random_determinism_and_seed_salts() {
        let mut r1 = WorldgenRandom::legacy(0);
        let mut r2 = WorldgenRandom::legacy(0);
        r1.set_large_feature_seed(123456789, -7, 13);
        r2.set_large_feature_seed(123456789, -7, 13);
        for _ in 0..32 {
            assert_eq!(r1.next_int(), r2.next_int());
            assert_eq!(r1.next_long(), r2.next_long());
            assert_eq!(r1.next_boolean(), r2.next_boolean());
            assert_eq!(r1.next_float().to_bits(), r2.next_float().to_bits());
            assert_eq!(r1.next_double().to_bits(), r2.next_double().to_bits());
            assert_eq!(
                r1.next_bounded(13).expect("bound 13"),
                r2.next_bounded(13).expect("bound 13")
            );
            assert_eq!(
                r1.next_bounded(16).expect("bound 16"),
                r2.next_bounded(16).expect("bound 16")
            );
            assert_eq!(r1.next_bounded(1).expect("bound 1"), 0);
            assert_eq!(r2.next_bounded(1).expect("bound 1"), 0);
        }

        // Verify exact Mojang setLargeFeatureWithSalt formula
        let mut salted = WorldgenRandom::legacy(0);
        salted.set_large_feature_with_salt(987654321, 5, -9, 10387313);
        let expected_seed = 5i64
            .wrapping_mul(341_873_128_712)
            .wrapping_add((-9i64).wrapping_mul(132_897_987_541))
            .wrapping_add(987654321)
            .wrapping_add(10387313);
        let mut manual = WorldgenRandom::legacy(expected_seed);
        for _ in 0..16 {
            assert_eq!(salted.next_int(), manual.next_int());
        }

        // Fail-closed bound validation
        assert!(r1.next_bounded(0).is_err());
        assert!(matches!(
            draw_legacy_random(&mut r1, LargeRandomRequest::DecorationBoolean)
                .expect("boolean draw"),
            LargeRandomDraw::Boolean(_)
        ));
        assert!(matches!(
            draw_legacy_random(&mut r1, LargeRandomRequest::DecorationBounded(7))
                .expect("bounded draw"),
            LargeRandomDraw::Bounded(v) if v < 7
        ));
    }

    #[test]
    fn nether_fortress_full_start_and_rasterization() {
        let assets = pinned_assets();
        let air = state_id_of(assets, "minecraft:air");
        let netherrack = state_id_of(assets, "minecraft:netherrack");

        let plan_a = generate_nether_fortress(assets, 202603, 4, -3)
            .expect("nether fortress must generate cleanly");
        let plan_b = generate_nether_fortress(assets, 202603, 4, -3)
            .expect("nether fortress must be deterministic");
        assert_eq!(plan_a.structure_id, "minecraft:fortress");
        assert_eq!(plan_a.pieces.len(), plan_b.pieces.len());
        assert!(plan_a.pieces.len() >= 10);
        assert_eq!(plan_a.pieces[0].name, "StartPiece");
        assert!(P1Box::min(&plan_a.bounding_box)[1] >= 48);

        let mut seen_blocks: BTreeSet<String> = BTreeSet::new();
        let mut seen_blaze_spawner = false;
        let mut seen_nether_chest = false;
        let mut seen_fluid_tick = false;
        for seed_off in 0..6i64 {
            let plan = generate_nether_fortress(assets, 202603 + seed_off, 4, -3)
                .expect("fortress plan");
            let (cx0, cx1, cz0, cz1) = chunk_range_for_box(plan.bounding_box);
            let mut rng = WorldgenRandom::legacy(77 + seed_off);
            for cx in cx0..=cx1 {
                for cz in cz0..=cz1 {
                    let writes = plan
                        .rasterize_chunk(
                            assets,
                            LargeRasterChunk{chunk_x:cx,chunk_z:cz,min_y:0,height:128},
                            |p| {
                                Ok(solid_terrain(
                                    if p[1] < 32 { netherrack } else { air },
                                    false,
                                    None,
                                    None,
                                ))
                            },
                            |req| draw_legacy_random(&mut rng, req),
                            |_, _| Ok(()),
                        )
                        .expect("fortress chunk rasterization must succeed");
                    for w in &writes.block_writes {
                        seen_blocks.insert(block_name_of(assets, w.state_id).to_owned());
                    }
                    if writes
                        .spawner_intents
                        .iter()
                        .any(|s| s.entity_id == "minecraft:blaze")
                    {
                        seen_blaze_spawner = true;
                    }
                    if writes
                        .chest_intents
                        .iter()
                        .any(|c| c.loot_table == "minecraft:chests/nether_bridge")
                    {
                        seen_nether_chest = true;
                    }
                    if writes
                        .events
                        .iter()
                        .any(|e| matches!(e, LargePlacementEvent::FluidTick(_)))
                    {
                        seen_fluid_tick = true;
                    }
                }
            }
            if seen_blaze_spawner && seen_nether_chest && seen_fluid_tick {
                break;
            }
        }
        assert!(seen_blocks.contains("minecraft:nether_bricks"));
        assert!(seen_blocks.contains("minecraft:nether_brick_fence"));
        assert!(seen_blaze_spawner, "fortress must emit blaze spawner intent");
        assert!(
            seen_nether_chest,
            "fortress must emit nether_bridge chest intent"
        );
        assert!(seen_fluid_tick, "fortress entrance must schedule lava tick");
    }

    #[test]
    fn stronghold_all_13_pieces_portal_room_and_libraries() {
        let assets = pinned_assets();
        let stone = state_id_of(assets, "minecraft:stone");

        let mut found_library_seed = None;
        for s in 0..32i64 {
            let topo = generate_stronghold_topology(9001 + s, 12, -8, 63, -64)
                .expect("stronghold must converge with a portal room");
            assert_eq!(
                topo.pieces[topo.portal_index].kind,
                StrongholdPieceKind::PortalRoom
            );
            let plan = topo
                .into_placement_plan(assets)
                .expect("all 13 stronghold piece kinds must plan cleanly");
            assert_eq!(plan.structure_id, "minecraft:stronghold");
            assert_eq!(plan.pieces.len(), topo.pieces.len());
            if topo
                .pieces
                .iter()
                .any(|p| p.kind == StrongholdPieceKind::Library)
            {
                found_library_seed = Some((topo, plan));
                break;
            }
        }
        let (topo, plan) =
            found_library_seed.expect("stronghold topology must include a Library within 32 seeds");

        // Rasterize PortalRoom with forced >0.9 floats so all 12 eyes activate the 9 end_portal blocks
        let portal_piece = topo.portal_placement().expect("portal placement");
        let portal_plan =
            LargeStructurePlacementPlan::from_selected_pieces(assets, "minecraft:stronghold", vec![portal_piece])
                .expect("portal single plan");
        let (pcx0, pcx1, pcz0, pcz1) = chunk_range_for_box(portal_plan.bounding_box);
        let mut frame_count = 0usize;
        let mut end_portal_count = 0usize;
        let mut silverfish_spawners = 0usize;
        for cx in pcx0..=pcx1 {
            for cz in pcz0..=pcz1 {
                let w = portal_plan
                    .rasterize_chunk(
                        assets,
                        LargeRasterChunk{chunk_x:cx,chunk_z:cz,min_y:-64,height:384},
                        |_| Ok(solid_terrain(stone, false, None, None)),
                        |req| match req {
                            LargeRandomRequest::DecorationFloat => Ok(LargeRandomDraw::Float(0.95)),
                            other => {
                                let mut r = WorldgenRandom::legacy(1);
                                draw_legacy_random(&mut r, other)
                            }
                        },
                        |_, _| Ok(()),
                    )
                    .expect("portal room rasterization");
                for b in &w.block_writes {
                    match block_name_of(assets, b.state_id) {
                        "minecraft:end_portal_frame" => frame_count += 1,
                        "minecraft:end_portal" => end_portal_count += 1,
                        _ => {}
                    }
                }
                silverfish_spawners += w
                    .spawner_intents
                    .iter()
                    .filter(|s| s.entity_id == "minecraft:silverfish")
                    .count();
            }
        }
        assert_eq!(frame_count, 12, "PortalRoom must write 12 end_portal_frame blocks");
        assert_eq!(end_portal_count, 9, "all-12-eyes PortalRoom must write 9 end_portal blocks");
        assert_eq!(silverfish_spawners, 1, "PortalRoom must emit 1 silverfish spawner");

        // Rasterize BOTH a tall (2-story) and short (1-story) Library explicitly
        for (tall, expected_chests) in [(true, 2usize), (false, 1usize)] {
            let h = if tall { 11 } else { 6 };
            let lib_box = P1Box::half_open([0, 20, 0], [14, 20 + h, 15]).expect("lib box");
            let lib_topo = StrongholdTopology {
                pieces: vec![StrongholdTopologyPiece {
                    kind: StrongholdPieceKind::Library,
                    bounds: lib_box,
                    depth: 6,
                    orientation: LargeDirection::South,
                    door: StrongholdDoor::Wood,
                    fields: StrongholdPieceFields::Library { tall },
                }],
                portal_index: 0,
                attempts: 1,
            };
            let lib_piece = lib_topo.selected_piece(0).expect("library piece");
            let lib_plan = LargeStructurePlacementPlan::from_selected_pieces(
                assets,
                "minecraft:stronghold",
                vec![lib_piece],
            )
            .expect("library plan");
            let mut rng = WorldgenRandom::legacy(4242);
            let w = lib_plan
                .rasterize_chunk(
                    assets,
                    LargeRasterChunk{chunk_x:0,chunk_z:0,min_y:-64,height:384},
                    |_| Ok(solid_terrain(stone, false, None, None)),
                    |req| draw_legacy_random(&mut rng, req),
                    |_, _| Ok(()),
                )
                .expect("library rasterization");
            let names: BTreeSet<&str> = w
                .block_writes
                .iter()
                .map(|b| block_name_of(assets, b.state_id))
                .collect();
            assert!(names.contains("minecraft:bookshelf"));
            assert!(names.contains("minecraft:oak_planks"));
            assert!(names.contains("minecraft:wall_torch"));
            assert!(names.contains("minecraft:cobweb"));
            if tall {
                assert!(names.contains("minecraft:oak_fence"));
                assert!(names.contains("minecraft:ladder"));
                assert!(names.contains("minecraft:torch"));
            }
            let lib_chests: Vec<&LargeChestIntent> = w
                .chest_intents
                .iter()
                .filter(|c| c.loot_table == "minecraft:chests/stronghold_library")
                .collect();
            assert_eq!(lib_chests.len(), expected_chests);
        }

        // Rasterize a sample chunk intersecting the start piece of the full 13-piece Stronghold plan
        let (cx0, _, cz0, _) = chunk_range_for_box(plan.pieces[0].bounds);
        let mut rng = WorldgenRandom::legacy(555);
        let full_w = plan
            .rasterize_chunk(
                assets,
                LargeRasterChunk{chunk_x:cx0,chunk_z:cz0,min_y:-64,height:384},
                |_| Ok(solid_terrain(stone, false, None, None)),
                |req| draw_legacy_random(&mut rng, req),
                |_, _| Ok(()),
            )
            .expect("full stronghold chunk rasterize");
        assert!(!full_w.block_writes.is_empty());
    }

    #[test]
    fn mineshaft_normal_and_mesa_rasterizers_and_guards() {
        let assets = pinned_assets();
        let stone = state_id_of(assets, "minecraft:stone");
        let air = state_id_of(assets, "minecraft:air");
        let water = state_id_of(assets, "minecraft:water");

        // Normal & Mesa full topologies -> complete placement plans
        let normal_topo =
            generate_mineshaft_topology(112233, 3, 5, MineshaftType::Normal, 63, -64, |_, _| {
                Ok(64)
            })
            .expect("normal mineshaft topology");
        let mesa_topo =
            generate_mineshaft_topology(112233, 3, 5, MineshaftType::Mesa, 63, -64, |_, _| Ok(90))
                .expect("mesa mineshaft topology");
        let normal_plan = normal_topo
            .into_placement_plan(assets)
            .expect("normal mineshaft plan");
        let mesa_plan = mesa_topo
            .into_placement_plan(assets)
            .expect("mesa mineshaft plan");
        assert_eq!(normal_plan.structure_id, "minecraft:mineshaft");
        assert_eq!(mesa_plan.structure_id, "minecraft:mineshaft_mesa");
        assert!(normal_plan.pieces.len() >= 2);
        assert!(mesa_plan.pieces.len() >= 2);

        // Rasterize normal Room + Mesa Corridor + 2-floor Crossing + Stairs
        let room_chunk = P1Box::min(&normal_plan.pieces[0].bounds);
        let mut rng = WorldgenRandom::legacy(101);
        let normal_w = normal_plan
            .rasterize_chunk(
                assets,
                LargeRasterChunk{chunk_x:room_chunk[0].div_euclid(16),chunk_z:room_chunk[2].div_euclid(16),min_y:-64,height:384},
                |p| {
                    Ok(solid_terrain(
                        if p[1] < 70 { stone } else { air },
                        false,
                        Some("minecraft:plains"),
                        Some(70),
                    ))
                },
                |req| draw_legacy_random(&mut rng, req),
                |_, _| Ok(()),
            )
            .expect("normal mineshaft chunk");
        assert!(
            normal_w
                .block_writes
                .iter()
                .any(|w| block_name_of(assets, w.state_id) == "minecraft:cave_air")
        );

        // Controlled MineshaftCorridor: rails + spider spawner + chest_minecart + dark_oak Mesa + pillar/chain
        let corr_bounds = P1Box::half_open([2, 20, 2], [5, 23, 12]).expect("corridor bounds");
        let corr_piece = PlannedLargePiece::mineshaft_corridor(
            corr_bounds,
            1,
            LargeDirection::South,
            MineshaftType::Mesa,
            MineshaftCorridorSpec{has_rails:true,spider_corridor:true,spawner_placed:false,sections:2},
        )
        .expect("mesa corridor piece");
        let cross_bounds = P1Box::half_open([8, 20, 4], [13, 27, 9]).expect("crossing bounds");
        let cross_piece =
            PlannedLargePiece::mineshaft_crossing(cross_bounds, 1, MineshaftType::Mesa, true)
                .expect("mesa 2-floor crossing piece");
        let mesa_combo = LargeStructurePlacementPlan::from_selected_pieces(
            assets,
            "minecraft:mineshaft_mesa",
            vec![corr_piece, cross_piece],
        )
        .expect("mesa combo plan");

        // Solid stone surrounding the corridor & crossing so supports, cobwebs, rails,
        // torches, cave_spider spawner, chest_minecart (needs air here + solid below),
        // and 2-floor crossing pillars all trigger deterministically.
        let mut draw_step = 0u32;
        let combo_w = mesa_combo
            .rasterize_chunk(
                assets,
                LargeRasterChunk{chunk_x:0,chunk_z:0,min_y:-64,height:384},
                |_| Ok(solid_terrain(stone, false, Some("minecraft:badlands"), Some(80))),
                |req| {
                    draw_step += 1;
                    match req {
                        LargeRandomRequest::DecorationFloat => {
                            let f = if draw_step.is_multiple_of(3) { 0.75 } else { 0.03 };
                            Ok(LargeRandomDraw::Float(f))
                        }
                        LargeRandomRequest::DecorationBounded(100) => {
                            Ok(LargeRandomDraw::Bounded(0))
                        }
                        LargeRandomRequest::DecorationBounded(4) => Ok(LargeRandomDraw::Bounded(1)),
                        LargeRandomRequest::DecorationBounded(_) => Ok(LargeRandomDraw::Bounded(0)),
                        LargeRandomRequest::DecorationBoolean => Ok(LargeRandomDraw::Boolean(true)),
                        LargeRandomRequest::BridgeFillerBound { .. } => {
                            Ok(LargeRandomDraw::Bounded(0))
                        }
                    }
                },
                |_, _| Ok(()),
            )
            .expect("mesa combo rasterize");
        assert!(draw_step > 0);
        let names: BTreeSet<&str> = combo_w
            .block_writes
            .iter()
            .map(|w| block_name_of(assets, w.state_id))
            .collect();
        assert!(names.contains("minecraft:dark_oak_planks"));
        assert!(names.contains("minecraft:dark_oak_fence"));
        assert!(names.contains("minecraft:rail"));
        assert!(names.contains("minecraft:wall_torch"));
        assert!(names.contains("minecraft:cobweb"));
        assert!(names.contains("minecraft:spawner"));
        assert!(
            combo_w
                .chest_intents
                .iter()
                .any(|c| c.loot_table == "minecraft:chests/abandoned_mineshaft"),
            "corridor must emit abandoned_mineshaft loot intent"
        );
        assert!(
            combo_w
                .entity_intents
                .iter()
                .any(|e| e.entity_id == "minecraft:chest_minecart"),
            "corridor must emit chest_minecart entity intent"
        );
        assert!(
            combo_w
                .spawner_intents
                .iter()
                .any(|s| s.entity_id == "minecraft:cave_spider"),
            "spider corridor must emit cave_spider spawner intent"
        );

        // Verify Mesa ravine-bridge corridor fills dark_oak_log pillars down to solid stone below
        // when no ceiling sits directly above y=23 (so placeSupport does not place fences above).
        let pillar_piece = PlannedLargePiece::mineshaft_corridor(
            corr_bounds,
            1,
            LargeDirection::South,
            MineshaftType::Mesa,
            MineshaftCorridorSpec{has_rails:false,spider_corridor:false,spawner_placed:false,sections:2},
        )
        .expect("mesa corridor for downward pillar");
        let pillar_plan = LargeStructurePlacementPlan::from_selected_pieces(
            assets,
            "minecraft:mineshaft_mesa",
            vec![pillar_piece],
        )
        .expect("mesa pillar plan");
        let mut rng_p = WorldgenRandom::legacy(19);
        let pillar_w = pillar_plan
            .rasterize_chunk(
                assets,
                LargeRasterChunk{chunk_x:0,chunk_z:0,min_y:-64,height:384},
                |p| {
                    let st = if p[1] <= 15 { stone } else { air };
                    Ok(solid_terrain(st, false, Some("minecraft:badlands"), Some(80)))
                },
                |req| draw_legacy_random(&mut rng_p, req),
                |_, _| Ok(()),
            )
            .expect("mesa pillar corridor");
        let pillar_names: BTreeSet<&str> = pillar_w
            .block_writes
            .iter()
            .map(|w| block_name_of(assets, w.state_id))
            .collect();
        assert!(pillar_names.contains("minecraft:dark_oak_planks"));
        assert!(
            pillar_names.contains("minecraft:dark_oak_log"),
            "ravine-bridging mesa corridor must fill dark_oak_log pillars down to cave floor"
        );

        // Verify iron_chain hangs up when floor is over deep air (>20 blocks) and solid stone is above
        let chain_piece = PlannedLargePiece::mineshaft_corridor(
            corr_bounds,
            1,
            LargeDirection::South,
            MineshaftType::Normal,
            MineshaftCorridorSpec{has_rails:false,spider_corridor:false,spawner_placed:false,sections:2},
        )
        .expect("normal corridor for chain");
        let chain_plan = LargeStructurePlacementPlan::from_selected_pieces(
            assets,
            "minecraft:mineshaft",
            vec![chain_piece],
        )
        .expect("chain plan");
        let mut rng_c = WorldgenRandom::legacy(7);
        let chain_w = chain_plan
            .rasterize_chunk(
                assets,
                LargeRasterChunk{chunk_x:0,chunk_z:0,min_y:-64,height:384},
                |p| {
                    // Air below y=20 (all the way down), solid stone at y>=26
                    let st = if p[1] >= 26 { stone } else { air };
                    Ok(solid_terrain(st, false, Some("minecraft:plains"), Some(80)))
                },
                |req| draw_legacy_random(&mut rng_c, req),
                |_, _| Ok(()),
            )
            .expect("chain corridor");
        let chain_names: BTreeSet<&str> = chain_w
            .block_writes
            .iter()
            .map(|w| block_name_of(assets, w.state_id))
            .collect();
        assert!(chain_names.contains("minecraft:oak_planks"));
        assert!(chain_names.contains("minecraft:oak_fence"));
        assert!(
            chain_names.contains("minecraft:iron_chain"),
            "hanging corridor must use MC 26.3 minecraft:iron_chain"
        );

        // Blocking biome (deep_dark) and liquid shell must cancel placement cleanly (0 writes)
        let blocked_biome = chain_plan
            .rasterize_chunk(
                assets,
                LargeRasterChunk{chunk_x:0,chunk_z:0,min_y:-64,height:384},
                |_| Ok(solid_terrain(stone, false, Some("minecraft:deep_dark"), Some(80))),
                |req| draw_legacy_random(&mut rng_c, req),
                |_, _| Ok(()),
            )
            .expect("deep_dark skip");
        assert!(blocked_biome.block_writes.is_empty());

        let blocked_liquid = chain_plan
            .rasterize_chunk(
                assets,
                LargeRasterChunk{chunk_x:0,chunk_z:0,min_y:-64,height:384},
                |_| Ok(solid_terrain(water, true, Some("minecraft:plains"), Some(80))),
                |req| draw_legacy_random(&mut rng_c, req),
                |_, _| Ok(()),
            )
            .expect("liquid skip");
        assert!(blocked_liquid.block_writes.is_empty());
    }

    #[test]
    fn ocean_monument_full_building_gold_core_elder_guardians_and_sponge_room() {
        let assets = pinned_assets();
        let water = state_id_of(assets, "minecraft:water");
        let gravel = state_id_of(assets, "minecraft:gravel");

        // Find a deterministic seed whose room graph contains a SimpleTop sponge room
        let mut chosen = None;
        for s in 0..64i64 {
            let topo = generate_ocean_monument_topology(424242 + s, 2, -4)
                .expect("monument topology must build cleanly");
            let has_sponge = topo
                .pieces
                .iter()
                .any(|p| matches!(p.kind, MonumentFittedRoom::SimpleTop));
            let plan = topo
                .into_placement_plan(assets)
                .expect("all 11 monument room types + building must plan cleanly");
            assert_eq!(plan.structure_id, "minecraft:monument");
            assert_eq!(plan.pieces[0].name, "OceanMonumentBuilding");
            assert_eq!(plan.pieces.len(), topo.pieces.len() + 1);
            if has_sponge {
                chosen = Some(plan);
                break;
            }
        }
        let plan = chosen.expect("monument must produce a SimpleTop sponge room within 64 seeds");

        let (cx0, cx1, cz0, cz1) = chunk_range_for_box(plan.bounding_box);
        let mut final_blocks: BTreeMap<[i32; 3], u32> = BTreeMap::new();
        let mut elder_guardians = 0usize;
        let mut rng = WorldgenRandom::legacy(8888);
        for cx in cx0..=cx1 {
            for cz in cz0..=cz1 {
                let w = plan
                    .rasterize_chunk(
                        assets,
                        LargeRasterChunk{chunk_x:cx,chunk_z:cz,min_y:-64,height:384},
                        |p| {
                            let (st, liq) = if p[1] <= 34 {
                                (gravel, false)
                            } else {
                                (water, true)
                            };
                            Ok(solid_terrain(st, liq, None, None))
                        },
                        |req| draw_legacy_random(&mut rng, req),
                        |_, _| Ok(()),
                    )
                    .expect("monument chunk rasterization");
                for b in &w.block_writes {
                    let wp = [cx * 16 + i32::from(b.local_x), b.y, cz * 16 + i32::from(b.local_z)];
                    final_blocks.insert(wp, b.state_id);
                }
                for e in &w.entity_intents {
                    if e.entity_id == "minecraft:elder_guardian" {
                        assert!(e.heal_to_max);
                        elder_guardians += 1;
                    }
                }
            }
        }
        let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
        for &sid in final_blocks.values() {
            let name = block_name_of(assets, sid);
            *counts.entry(name).or_insert(0) += 1;
        }
        assert_eq!(
            counts.get("minecraft:gold_block").copied().unwrap_or(0),
            8,
            "OceanMonument core must place exactly 8 gold blocks"
        );
        assert_eq!(
            elder_guardians, 3,
            "OceanMonument must emit exactly 3 Elder Guardian intents (2 wings + penthouse)"
        );
        assert!(
            counts.get("minecraft:wet_sponge").copied().unwrap_or(0) > 0,
            "OceanMonument SimpleTop room must place wet_sponge blocks"
        );
        assert!(counts.get("minecraft:prismarine").copied().unwrap_or(0) > 100);
        assert!(counts.get("minecraft:prismarine_bricks").copied().unwrap_or(0) > 100);
        assert!(counts.get("minecraft:dark_prismarine").copied().unwrap_or(0) > 10);
        assert!(counts.get("minecraft:sea_lantern").copied().unwrap_or(0) > 10);
        // Verify perimeter support columns descended below y=39 down to gravel floor (y=35)
        assert!(
            final_blocks
                .iter()
                .any(|(p, &sid)| p[1] == 35 && block_name_of(assets, sid) == "minecraft:prismarine_bricks"),
            "MonumentBuilding perimeter pillars must fill down to ocean floor"
        );
    }

    #[test]
    fn woodland_mansion_3_floor_placer_templates_and_data_markers() {
        let assets = pinned_assets();
        let air = state_id_of(assets, "minecraft:air");

        // Find a deterministic seed whose 3-floor MansionGrid has an active 3rd floor
        let mut chosen_plan = None;
        for seed_off in 0..16i64 {
            let world_seed = 263001 + seed_off;
            let mut probe = WorldgenRandom::legacy(0);
            probe.set_large_feature_seed(world_seed, -2, 3);
            let rot = [
                BlockRotation::None,
                BlockRotation::Clockwise90,
                BlockRotation::Clockwise180,
                BlockRotation::Counterclockwise90,
            ][probe.next_bounded(4).expect("rot draw") as usize];
            let topo = generate_woodland_mansion_topology(world_seed, -2, 3, rot)
                .expect("mansion topology");
            let mut third_floor_house_cells = 0usize;
            for z in 0..11 {
                for x in 0..11 {
                    if (1..=4).contains(&topo.third_floor_grid.get(x, z)) {
                        third_floor_house_cells += 1;
                    }
                }
            }
            let plan = generate_woodland_mansion(assets, world_seed, -2, 3, 64)
                .expect("woodland mansion must generate and place cleanly");
            if third_floor_house_cells > 0 {
                chosen_plan = Some(plan);
                break;
            }
        }
        let plan = chosen_plan.expect("woodland mansion must produce an active 3rd floor");
        assert_eq!(plan.structure_id, "minecraft:mansion");
        assert!(plan.pieces.len() > 80, "full 3-floor mansion must emit >80 templates");
        assert!(
            plan.pieces
                .iter()
                .any(|p| p.template_name.as_deref() == Some("minecraft:woodland_mansion/entrance"))
        );
        assert!(
            plan.pieces
                .iter()
                .any(|p| p.template_name.as_deref() == Some("minecraft:woodland_mansion/roof"))
        );
        assert!(
            plan.pieces
                .iter()
                .any(|p| p.template_name.as_deref() == Some("minecraft:woodland_mansion/corridor_floor"))
        );
        assert!(
            plan.pieces
                .iter()
                .any(|p| p.template_name.as_deref() == Some("minecraft:woodland_mansion/small_wall")),
            "active 3rd floor mansion must emit small_wall pieces"
        );
        // Every emitted template must exist in pinned server.jar assets
        for piece in &plan.pieces {
            let tpl = piece
                .template_name
                .as_deref()
                .expect("mansion piece must carry template_name");
            assert!(
                assets.templates.contains_key(tpl),
                "emitted template {tpl} must exist in server.jar"
            );
        }

        // Rasterize all intersecting chunks and verify blocks, template intents, chests, and mob markers
        let (cx0, cx1, cz0, cz1) = chunk_range_for_box(plan.bounding_box);
        let mut total_blocks = 0usize;
        let mut total_templates = 0usize;
        let mut mansion_chests = 0usize;
        let mut seen_entities: BTreeSet<&'static str> = BTreeSet::new();
        let mut rng = WorldgenRandom::legacy(31415);
        for cx in cx0..=cx1 {
            for cz in cz0..=cz1 {
                let w = plan
                    .rasterize_chunk(
                        assets,
                        LargeRasterChunk{chunk_x:cx,chunk_z:cz,min_y:-64,height:384},
                        |_| Ok(solid_terrain(air, false, None, None)),
                        |req| draw_legacy_random(&mut rng, req),
                        |_, _| Ok(()),
                    )
                    .expect("mansion chunk rasterization");
                total_blocks += w.block_writes.len();
                total_templates += w.template_intents.len();
                for c in &w.chest_intents {
                    assert_eq!(c.loot_table, "minecraft:chests/woodland_mansion");
                    assert!(c.chest_state.is_some());
                    mansion_chests += 1;
                }
                for e in &w.entity_intents {
                    seen_entities.insert(e.entity_id);
                }
            }
        }
        assert!(total_blocks > 5_000, "mansion must write thousands of blocks");
        assert!(total_templates > 80);
        assert!(
            seen_entities.contains("minecraft:vindicator"),
            "mansion must emit vindicator entity intents"
        );
        assert!(
            seen_entities.contains("minecraft:evoker"),
            "mansion must emit evoker entity intents"
        );
        // Verify direct allay + chest marker resolution on pinned official templates
        let find_marker_tpl = |pred: &dyn Fn(&str) -> bool| -> String {
            assets
                .templates
                .iter()
                .find(|(k, raw)| {
                    k.starts_with("minecraft:woodland_mansion/")
                        && raw.blocks.iter().any(|b| {
                            b.block_entity
                                .as_ref()
                                .and_then(|n| n.get_str("metadata"))
                                .is_some_and(pred)
                        })
                })
                .map(|(k, _)| k.clone())
                .expect("pinned server.jar must contain matching woodland_mansion marker template")
        };
        let allay_tpl = find_marker_tpl(&|m| m == "Group of Allays");
        let chest_tpl = find_marker_tpl(&|m| m.starts_with("Chest"));
        let mut found_allay = false;
        let mut found_chest_marker = mansion_chests > 0;
        for tpl in [allay_tpl, chest_tpl] {
            let piece = PlannedLargePiece::mansion_template(
                assets,
                &tpl,
                TemplateTransform {
                    origin: [0, 64, 0],
                    pivot: [0; 3],
                    mirror: BlockMirror::None,
                    rotation: BlockRotation::Clockwise90,
                },
            )
            .expect("marker template piece");
            let single_plan = LargeStructurePlacementPlan::from_selected_pieces(
                assets,
                "minecraft:mansion",
                vec![piece],
            )
            .expect("marker single plan");
            let (acx0, acx1, acz0, acz1) = chunk_range_for_box(single_plan.bounding_box);
            for cx in acx0..=acx1 {
                for cz in acz0..=acz1 {
                    let w = single_plan
                        .rasterize_chunk(
                            assets,
                            LargeRasterChunk{chunk_x:cx,chunk_z:cz,min_y:-64,height:384},
                            |_| Ok(solid_terrain(air, false, None, None)),
                            |req| draw_legacy_random(&mut rng, req),
                            |_, _| Ok(()),
                        )
                        .expect("marker chunk");
                    for e in &w.entity_intents {
                        if e.entity_id == "minecraft:allay" {
                            let count = e.count.resolve(|b| rng.next_bounded(b)).expect("allay count");
                            assert!((1..=3).contains(&count));
                            found_allay = true;
                        }
                    }
                    for c in &w.chest_intents {
                        assert_eq!(c.loot_table, "minecraft:chests/woodland_mansion");
                        assert!(c.chest_state.is_some());
                        found_chest_marker = true;
                    }
                }
            }
        }
        assert!(found_allay, "allay template must emit Group of Allays entity intent");
        assert!(
            found_chest_marker,
            "mansion chest marker must emit minecraft:chests/woodland_mansion intent"
        );
    }

    #[test]
    fn chunk_clipping_and_negative_oob_guards() {
        let assets = pinned_assets();
        let stone = state_id_of(assets, "minecraft:stone");

        // Negative chunk coordinates (-5, -7) with negative min_y = -64
        let plan = generate_nether_fortress(assets, 99999, -5, -7)
            .expect("negative-coord fortress plan");
        let (_, cx1, _, cz1) = chunk_range_for_box(plan.bounding_box);
        let (target_cx, _, target_cz, _) = chunk_range_for_box(plan.pieces[0].bounds);
        assert!(target_cx < 0 && target_cz < 0);
        let mut rng = WorldgenRandom::legacy(123);
        let writes = plan
            .rasterize_chunk(
                assets,
                LargeRasterChunk{chunk_x:target_cx,chunk_z:target_cz,min_y:-64,height:384},
                |_| Ok(solid_terrain(stone, false, None, None)),
                |req| draw_legacy_random(&mut rng, req),
                |_, _| Ok(()),
            )
            .expect("negative chunk rasterize");
        assert!(!writes.block_writes.is_empty());
        for b in &writes.block_writes {
            assert!(b.local_x < 16 && b.local_z < 16);
            assert!((-64..320).contains(&b.y));
        }
        let clip_x0 = target_cx * 16;
        let clip_z0 = target_cz * 16;
        for c in &writes.chest_intents {
            assert!((clip_x0..clip_x0 + 16).contains(&c.pos[0]));
            assert!((clip_z0..clip_z0 + 16).contains(&c.pos[2]));
        }
        for s in &writes.spawner_intents {
            assert!((clip_x0..clip_x0 + 16).contains(&s.pos[0]));
            assert!((clip_z0..clip_z0 + 16).contains(&s.pos[2]));
        }

        // Far disjoint chunk produces zero writes and zero intents
        let empty = plan
            .rasterize_chunk(
                assets,
                LargeRasterChunk{chunk_x:cx1 + 50,chunk_z:cz1 + 50,min_y:-64,height:384},
                |_| Ok(solid_terrain(stone, false, None, None)),
                |req| draw_legacy_random(&mut rng, req),
                |_, _| Ok(()),
            )
            .expect("disjoint chunk");
        assert!(empty.block_writes.is_empty());
        assert!(empty.chest_intents.is_empty());
        assert!(empty.spawner_intents.is_empty());
        assert!(empty.entity_intents.is_empty());

        // Fail-closed invalid bounds/height/overflow/index guards
        assert!(
            plan.rasterize_piece_chunk(
                assets,
                plan.pieces.len(),
                LargeRasterChunk{chunk_x:target_cx,chunk_z:target_cz,min_y:-64,height:384},
                |_| Ok(solid_terrain(stone, false, None, None)),
                |req| draw_legacy_random(&mut rng, req),
            )
            .is_err()
        );
        assert!(
            plan.rasterize_piece_chunk(
                assets,
                0,
                LargeRasterChunk{chunk_x:target_cx,chunk_z:target_cz,min_y:-64,height:0},
                |_| Ok(solid_terrain(stone, false, None, None)),
                |req| draw_legacy_random(&mut rng, req),
            )
            .is_err()
        );
        assert!(
            plan.rasterize_piece_chunk(
                assets,
                0,
                LargeRasterChunk{chunk_x:i32::MAX,chunk_z:0,min_y:-64,height:384},
                |_| Ok(solid_terrain(stone, false, None, None)),
                |req| draw_legacy_random(&mut rng, req),
            )
            .is_err()
        );

        // LargeChestIntent::stamp_created_chest identity & non-empty guards
        let mut intent = LargeChestIntent {
            pos: [-12, 50, -34],
            loot_table: "minecraft:chests/stronghold_library",
            loot_seed: None,
            chest_state: None,
            clears_needed_flag: false,
        };
        let mut bad_nbt = NbtCompound::new();
        bad_nbt.insert("id", NbtTag::String("minecraft:barrel".to_owned()));
        assert!(intent.stamp_created_chest(&mut bad_nbt, || Ok(42)).is_err());
        let mut good_nbt = NbtCompound::new();
        good_nbt.insert("id", NbtTag::String("minecraft:chest".to_owned()));
        good_nbt.insert("x", NbtTag::Int(-12));
        good_nbt.insert("y", NbtTag::Int(50));
        good_nbt.insert("z", NbtTag::Int(-34));
        intent
            .stamp_created_chest(&mut good_nbt, || Ok(987654))
            .expect("valid chest stamp");
        assert_eq!(intent.loot_seed, Some(987654));
        assert_eq!(
            good_nbt.get_str("LootTable"),
            Some("minecraft:chests/stronghold_library")
        );
        assert_eq!(good_nbt.get_long("LootTableSeed"), Some(987654));
        // Second stamp on already-seeded chest fails closed
        assert!(intent.stamp_created_chest(&mut good_nbt, || Ok(111)).is_err());
    }
}
