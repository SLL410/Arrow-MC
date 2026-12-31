#![forbid(unsafe_code)]
//! Pinned MC 26.3 dimension terrain and structure routines. The actual
//! dimension noise/material programs produce a local chunk postimage.
//! Structure selection, entity creation, decoration and world publication
//! still require their native owners; a postimage is not a live receipt.
use std::collections::{BTreeMap, BTreeSet};
use arrow_protocol::generated::{blocks, registries::entity_type};
use arrow_protocol::nbt::NbtCompound;
use serde_json::Value;
use crate::block_props::{BlockMirror, BlockRotation, BlockStateTransforms};
use crate::worldgen::{NoiseSettings, WorldgenAssets, CompiledDensityGraph, DensityCursor,
    DimensionMaterialProgram, DimensionMaterialPoint, quantize_climate_coordinate};

#[derive(Debug, thiserror::Error)]
pub enum DimensionStructureError {
    #[error("missing official registry asset: {0}")] MissingAsset(String),
    #[error("invalid worldgen data or argument: {0}")] Invalid(&'static str),
    #[error("missing exact block state: {0}")] BlockState(String),
    #[error("worldgen coordinates or arithmetic overflow")] Overflow,
    #[error(transparent)] Asset(#[from] crate::worldgen::AssetError),
}
pub type GenerationResult<T> = Result<T, DimensionStructureError>;
fn invalid(s: &'static str) -> DimensionStructureError { DimensionStructureError::Invalid(s) }
fn require(ok: bool, message: &'static str) -> GenerationResult<()> {
    if ok { Ok(()) } else { Err(invalid(message)) }
}
fn add(a: i32, b: i32) -> GenerationResult<i32> {
    a.checked_add(b).ok_or(DimensionStructureError::Overflow)
}
fn chunk_min(c: i32) -> GenerationResult<i32> {
    c.checked_mul(16).ok_or(DimensionStructureError::Overflow)
}
fn default_state(transforms: &BlockStateTransforms, name: &str) -> GenerationResult<u32> {
    let id=blocks::default_state_id(name).and_then(|v|u32::try_from(v).ok())
        .ok_or_else(||DimensionStructureError::BlockState(name.to_owned()))?;
    require(transforms.describe(id).is_some_and(|v|v.name==name),"registry default mismatch")?;
    Ok(id)
}
fn state_with(transforms:&BlockStateTransforms,name:&str,changes:&[(&str,&str)])->GenerationResult<u32>{
    let id=default_state(transforms,name)?;
    let mut key=transforms.describe(id).ok_or_else(||DimensionStructureError::BlockState(name.to_owned()))?.clone();
    for &(k,v) in changes{
        let property=key.properties.get_mut(k).ok_or_else(||DimensionStructureError::BlockState(format!("{name}:{k}")))?;
        *property=v.to_owned();
    }
    transforms.resolve_exact(&key).ok_or_else(||DimensionStructureError::BlockState(format!("{name}:{:?}",key.properties)))
}
/// Actual parsed dimension settings; no synthetic height proxy.
pub fn nether_settings(assets:&WorldgenAssets)->GenerationResult<&NoiseSettings>{
    dimension_settings(assets,"minecraft:nether",32,"minecraft:netherrack","minecraft:lava",false)
}
pub fn end_settings(assets:&WorldgenAssets)->GenerationResult<&NoiseSettings>{
    dimension_settings(assets,"minecraft:end",0,"minecraft:end_stone","minecraft:air",true)
}
fn dimension_settings<'a>(assets:&'a WorldgenAssets,id:&str,sea:i32,stone:&str,fluid:&str,no_mobs:bool)->GenerationResult<&'a NoiseSettings>{
    let settings=assets.noise_settings.get(id).ok_or_else(||DimensionStructureError::MissingAsset(id.to_owned()))?;
    require(settings.min_y==0&&settings.height==128&&settings.sea_level==sea
        &&settings.legacy_random_source&&settings.disable_mob_generation==no_mobs
        &&settings.default_block==default_state(&assets.transforms,stone)?
        &&settings.default_fluid==default_state(&assets.transforms,fluid)?,"dimension settings differ from pinned 26.3")?;
    for key in ["chunk_surface_level","continents","depth","erosion","final_density","ridges","temperature","vegetation"]{
        require(settings.router.contains_key(key),"missing dimension density router entry")?;
    }
    Ok(settings)
}

/// LegacyRandomSource/BitRandomSource stream, not the crate's xoroshiro.
#[derive(Debug,Clone)]
pub struct LegacyWorldgenRandom{state:u64}
impl LegacyWorldgenRandom{
    const MULTIPLIER:u64=0x5deece66d;
    const MASK:u64=(1u64<<48)-1;
    pub fn from_seed(seed:i64)->Self{Self{state:(seed as u64^Self::MULTIPLIER)&Self::MASK}}
    fn advance(&mut self){self.state=self.state.wrapping_mul(Self::MULTIPLIER).wrapping_add(11)&Self::MASK;}
    fn next_bits(&mut self,bits:u32)->u32{self.advance();(self.state>>(48-bits))as u32}
    pub fn next_long(&mut self)->i64{
        let high=self.next_bits(32)as i32 as i64;let low=self.next_bits(32)as i32 as i64;
        (high<<32).wrapping_add(low)
    }
    pub fn next_float(&mut self)->f32{self.next_bits(24) as f32*(1.0/16_777_216.0)}
    pub fn next_int(&mut self,bound:u32)->GenerationResult<u32>{
        require(bound>0&&bound<=i32::MAX as u32,"legacy RNG bound")?;
        if bound.is_power_of_two(){return Ok(((u64::from(bound)*u64::from(self.next_bits(31)))>>31)as u32);}
        loop{let bits=self.next_bits(31);let value=bits%bound;
            if (bits-value).wrapping_add(bound-1)<=i32::MAX as u32{return Ok(value);}
        }
    }
    /// setDecorationSeed uses minimum BLOCK coordinates, signed long wrapping.
    pub fn for_decoration(seed:i64,cx:i32,cz:i32)->GenerationResult<Self>{
        let mut rng=Self::from_seed(seed);let a=rng.next_long()|1;let b=rng.next_long()|1;
        let decorated=i64::from(chunk_min(cx)?).wrapping_mul(a)
            .wrapping_add(i64::from(chunk_min(cz)?).wrapping_mul(b))^seed;
        Ok(Self::from_seed(decorated))
    }
}
/// MultiNoiseBiomeSourceParameterList$Preset$1: five actual temperature /
/// vegetation / offset points. Previous leaf wins equal distances, as RTree.
#[derive(Debug,Default)]
pub struct NetherBiomeSampler{last:Option<usize>}
impl NetherBiomeSampler{
    const NAMES:[&'static str;5]=["minecraft:nether_wastes","minecraft:soul_sand_valley",
        "minecraft:crimson_forest","minecraft:warped_forest","minecraft:basalt_deltas"];
    const POINTS:[[f32;3];5]=[[0.0,0.0,0.0],[0.0,-0.5,0.0],[0.4,0.0,0.0],[0.0,0.5,0.375],[-0.5,0.0,0.175]];
    pub fn find(&mut self,temperature:f32,vegetation:f32)->GenerationResult<&'static str>{
        require(temperature.is_finite()&&vegetation.is_finite(),"nonfinite Nether density climate")?;
        let t=i128::from(quantize_climate_coordinate(temperature));
        let h=i128::from(quantize_climate_coordinate(vegetation));
        let distance=|i:usize|->GenerationResult<i128>{
            let [a,b,o]=Self::POINTS[i].map(quantize_climate_coordinate);
            let t=t-i128::from(a);let h=h-i128::from(b);let o=i128::from(o);
            t.checked_mul(t).and_then(|v|h.checked_mul(h).and_then(|w|v.checked_add(w)))
                .and_then(|v|v.checked_add(o*o)).ok_or(DimensionStructureError::Overflow)
        };
        let mut index=self.last.unwrap_or(0);let mut best=distance(index)?;
        // Five leaves: stable ascending absolute parameter centers.
        for i in [0,2,1,4,3]{let next=distance(i)?;if next<best{index=i;best=next;}}
        self.last=Some(index);Ok(Self::NAMES[index])
    }
}

/// EndIslandFunction.compileSampler: legacy world seed, 17292 nextInt
/// draws, SimplexNoise(random,true). Zero offsets still consume the
/// three nextDouble draws in GradientNoise's constructor.
#[derive(Debug,Clone)]
pub struct EndIslandSampler{permutation:[u8;256]}
impl EndIslandSampler{
    pub fn new(seed:i64)->GenerationResult<Self>{
        let mut rng=LegacyWorldgenRandom::from_seed(seed);
        for _ in 0..(17_292+6){rng.advance();}
        let mut permutation=std::array::from_fn(|i|i as u8);
        for i in 0..256usize{let offset=rng.next_int((256-i)as u32)?as usize;permutation.swap(i,i+offset);}
        Ok(Self{permutation})
    }
    fn perm(&self,i:i32)->i32{i32::from(self.permutation[(i&255)as usize])}
    fn simplex(&self,x:f64,z:f64)->f32{
        const GRADIENT:[[f64;2];12]=[[1.,1.],[-1.,1.],[1.,-1.],[-1.,-1.],
            [1.,0.],[-1.,0.],[1.,0.],[-1.,0.],[0.,1.],[0.,-1.],[0.,1.],[0.,-1.]];
        let root=3.0f64.sqrt();let f2=0.5*(root-1.0);let g2=(3.0-root)/6.0;
        let skew=(x+z)*f2;let i=(x+skew).floor()as i32;let j=(z+skew).floor()as i32;
        let unskew=f64::from(i.wrapping_add(j))*g2;
        let x0=x-(f64::from(i)-unskew);let z0=z-(f64::from(j)-unskew);
        let (a,b)=if x0>z0{(1,0)}else{(0,1)};
        let x1=x0-f64::from(a)+g2;let z1=z0-f64::from(b)+g2;
        let x2=x0-1.0+2.0*g2;let z2=z0-1.0+2.0*g2;
        let ii=i&255;let jj=j&255;
        let g0=(self.perm(ii+self.perm(jj))%12)as usize;
        let g1=(self.perm(ii+a+self.perm(jj+b))%12)as usize;
        let g2i=(self.perm(ii+1+self.perm(jj+1))%12)as usize;
        let corner=|g:usize,x:f64,z:f64|{
            let t=0.5-x*x-z*z;
            if t<0.0{0.0}else{let t=t*t;t*t*(GRADIENT[g][0]*x+GRADIENT[g][1]*z)}
        };
        (70.0*(corner(g0,x0,z0)+corner(g1,x1,z1)+corner(g2i,x2,z2)))as f32
    }
    /// Actual 26.3 outer-island erosion, not old radial central height.
    pub fn erosion(&self,block_x:i32,block_z:i32)->f32{
        let x=block_x/8;let z=block_z/8;
        let center_x=x/2;let center_z=z/2;let dx=x%2;let dz=z%2;
        let mut height=-100.0f32;
        for i in -12..=12{for j in -12..=12{
            let sx=i64::from(center_x+i);let sz=i64::from(center_z+j);
            if sx*sx+sz*sz<=4096||self.simplex(sx as f64,sz as f64)>= -0.9{continue;}
            let f=((sx as f32).abs()*3439.0+(sz as f32).abs()*147.0)%13.0+9.0;
            let a=(dx-2*i)as f32;let b=(dz-2*j)as f32;
            height=height.max((100.0-(a*a+b*b).sqrt()*f).clamp(-100.0,80.0));
        }}
        (height-8.0)/128.0
    }
    /// TheEndBiomeSource uses quart positions, central radius in chunk
    /// coordinates, then actual erosion at the center of the outer chunk.
    pub fn biome(&self,quart_x:i32,quart_z:i32)->GenerationResult<&'static str>{
        let x=quart_x.div_euclid(4);let z=quart_z.div_euclid(4);
        if i64::from(x)*i64::from(x)+i64::from(z)*i64::from(z)<=4096{return Ok("minecraft:the_end");}
        let e=self.erosion(add(chunk_min(x)?,8)?,add(chunk_min(z)?,8)?);
        Ok(if e>0.25{"minecraft:end_highlands"}else if e>= -0.0625{"minecraft:end_midlands"}
            else if e< -0.21875{"minecraft:small_end_islands"}else{"minecraft:end_barrens"})
    }
}

#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct ChunkClip{x:i32,z:i32,min_y:i32,max_y_exclusive:i32}
impl ChunkClip{
    pub fn new(x:i32,z:i32,min_y:i32,max_y_exclusive:i32)->GenerationResult<Self>{
        chunk_min(x)?;chunk_min(z)?;
        require(min_y<max_y_exclusive&&i64::from(max_y_exclusive)-i64::from(min_y)<=4096,"chunk vertical bounds")?;
        Ok(Self{x,z,min_y,max_y_exclusive})
    }
    pub fn chunk(self)->(i32,i32){(self.x,self.z)}
    pub fn vertical_range(self)->(i32,i32){(self.min_y,self.max_y_exclusive)}
    fn contains(self,p:[i32;3])->bool{
        p[0].div_euclid(16)==self.x&&p[2].div_euclid(16)==self.z&&p[1]>=self.min_y&&p[1]<self.max_y_exclusive
    }
}
#[derive(Debug,Clone,Copy)]
pub struct TemplateTransform{pub origin:[i32;3],pub pivot:[i32;3],pub mirror:BlockMirror,pub rotation:BlockRotation}
impl TemplateTransform{
    pub fn block(self,p:[i32;3])->GenerationResult<[i32;3]>{
        let (mut x,mut z)=(i64::from(p[0]),i64::from(p[2]));
        let (px,pz)=(i64::from(self.pivot[0]),i64::from(self.pivot[2]));
        match self.mirror{BlockMirror::None=>{},BlockMirror::LeftRight=>z = -z,BlockMirror::FrontBack=>x = -x}
        (x,z)=match self.rotation{
            BlockRotation::None=>(x,z),BlockRotation::Counterclockwise90=>(px-pz+z,px+pz-x),
            BlockRotation::Clockwise90=>(px+pz-z,pz-px+x),BlockRotation::Clockwise180=>(2*px-x,2*pz-z),
        };
        let to_int=|n:i64|i32::try_from(n).map_err(|_|DimensionStructureError::Overflow);
        Ok([to_int(x+i64::from(self.origin[0]))?,add(p[1],self.origin[1])?,to_int(z+i64::from(self.origin[2]))?])
    }
    pub fn entity(self,p:[f64;3])->GenerationResult<[f64;3]>{
        require(p.iter().all(|v|v.is_finite()),"nonfinite template entity coordinate")?;
        let (mut x,mut z)=(p[0],p[2]);let (px,pz)=(f64::from(self.pivot[0]),f64::from(self.pivot[2]));
        match self.mirror{BlockMirror::None=>{},BlockMirror::LeftRight=>z=1.-z,BlockMirror::FrontBack=>x=1.-x}
        (x,z)=match self.rotation{
            BlockRotation::None=>(x,z),BlockRotation::Counterclockwise90=>(px-pz+z,px+pz+1.-x),
            BlockRotation::Clockwise90=>(px+pz+1.-z,pz-px+x),BlockRotation::Clockwise180=>(2.*px+1.-x,2.*pz+1.-z),
        };
        let out=[x+f64::from(self.origin[0]),p[1]+f64::from(self.origin[1]),z+f64::from(self.origin[2])];
        require(out.iter().all(|v|v.is_finite()&&*v>=i32::MIN as f64&&*v<=i32::MAX as f64),"template entity position overflow")?;
        Ok(out)
    }
}
/// Transformed raw template data. Processors, DATA markers, subclass
/// entity orientation, loot RNG, block-entity insertion and waterlogging
/// remain distinct owner stages. NBT retained with exact transformed anchor.
#[derive(Debug,Clone)]
pub struct ProjectedTemplateBlock{pub position:[i32;3],pub state:u32,pub nbt:Option<NbtCompound>}
#[derive(Debug,Clone)]
pub struct ProjectedTemplateEntity{pub position:[f64;3],pub block_position:[i32;3],pub nbt:NbtCompound,pub transform:TemplateTransform}
#[derive(Debug)]
pub struct TemplateChunkProjection{pub template:String,pub palette:usize,pub blocks:Vec<ProjectedTemplateBlock>,pub entities:Vec<ProjectedTemplateEntity>}
pub fn project_template_chunk(assets:&WorldgenAssets,template_id:&str,palette_index:usize,transform:TemplateTransform,
    clip:ChunkClip)->GenerationResult<TemplateChunkProjection>{
    let template=assets.templates.get(template_id)?;
    let palette=template.palettes.get(palette_index).ok_or_else(||invalid("template palette index"))?;
    require(template.blocks.len()<=1_170_664&&template.entities.len()<=288,"pinned structure inventory bound")?;
    let mut states=BTreeMap::new();let mut positions=BTreeSet::new();
    let mut output=TemplateChunkProjection{template:template_id.to_owned(),palette:palette_index,blocks:Vec::new(),entities:Vec::new()};
    for block in &template.blocks{
        let p=transform.block(block.position)?;
        if !clip.contains(p){continue;}
        require(positions.insert(p),"duplicate transformed template block")?;
        let source=*palette.get(block.palette_index).ok_or_else(||invalid("template block palette index"))?;
        let state=if let Some(&value)=states.get(&source){value}else{
            let mirrored=assets.transforms.mirror(source,transform.mirror).ok_or_else(||DimensionStructureError::BlockState(source.to_string()))?;
            let rotated=assets.transforms.rotate(mirrored,transform.rotation).ok_or_else(||DimensionStructureError::BlockState(mirrored.to_string()))?;
            states.insert(source,rotated);rotated
        };
        output.blocks.push(ProjectedTemplateBlock{position:p,state,nbt:block.block_entity.clone()});
    }
    for entity in &template.entities{
        // Vanilla clips by transformed integer anchor, not floor of Vec3.
        let p=transform.block(entity.block_position)?;
        if clip.contains(p){
            output.entities.push(ProjectedTemplateEntity{position:transform.entity(entity.position)?,block_position:p,
                nbt:entity.nbt.clone(),transform});
        }
    }
    Ok(output)
}

/// Seeded EndSpikeFeature SpikeCacheLoader geometry.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct EndSpikeSpec{pub center_x:i32,pub center_z:i32,pub radius:i32,pub height:i32,pub guarded:bool}
pub fn end_spikes(seed:i64)->GenerationResult<Vec<EndSpikeSpec>>{
    let mut world_rng=LegacyWorldgenRandom::from_seed(seed);
    let mut rng=LegacyWorldgenRandom::from_seed(world_rng.next_long()&65535);
    let mut ids:[i32;10]=std::array::from_fn(|i|i as i32);
    for n in (2..=ids.len()).rev(){let j=rng.next_int(n as u32)?as usize;ids.swap(n-1,j);}
    Ok(ids.into_iter().enumerate().map(|(i,value)|{
        let angle=2.0*(-std::f64::consts::PI+0.3141592653589793*i as f64);
        EndSpikeSpec{center_x:(42.0*angle.cos()).floor()as i32,center_z:(42.0*angle.sin()).floor()as i32,
            radius:2+value/3,height:76+3*value,guarded:value==1||value==2}
    }).collect())
}
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum BlockPlanOperation{Set,DropPreviousIfDifferentThenSet}
#[derive(Debug,Clone,Copy)]
pub struct BlockPlacement{pub position:[i32;3],pub state:u32,pub operation:BlockPlanOperation}
#[derive(Debug,Clone,Copy)]
pub struct EndCrystalPlacement{pub position:[f64;3],pub pedestal:[i32;3]}
#[derive(Debug)]
pub struct SpikeChunkPlan{pub blocks:Vec<BlockPlacement>,pub crystals:Vec<EndCrystalPlacement>}
// Pinned data/minecraft/dimension_type/the_end.json has physical height
// 256. Noise settings height 128 is only terrain density extent.
pub const END_DIMENSION_MIN_Y:i32=0;
pub const END_DIMENSION_HEIGHT:i32=256;
fn feature<'a>(assets:&'a WorldgenAssets,id:&str)->GenerationResult<&'a Value>{
    assets.registries.get("feature").and_then(|v|v.get(id))
        .ok_or_else(||DimensionStructureError::MissingAsset(id.to_owned()))
}
/// Static obsidian/air/bars projection. Pedestal and fire are conditional
/// on actual native crystal creation; the intent does not claim an entity.
pub fn plan_spike_chunk(assets:&WorldgenAssets,seed:i64,clip:ChunkClip)->GenerationResult<SpikeChunkPlan>{
    end_settings(assets)?;
    let config=feature(assets,"minecraft:end_spike")?;
    require(config.get("type").and_then(Value::as_str)==Some("minecraft:end_spike")
        &&config.get("spikes").and_then(Value::as_array).is_some_and(Vec::is_empty),"official End spike configuration")?;
    require(clip.min_y==END_DIMENSION_MIN_Y&&clip.max_y_exclusive==END_DIMENSION_MIN_Y+END_DIMENSION_HEIGHT,"End spike physical dimension height")?;
    let mut out=SpikeChunkPlan{blocks:Vec::new(),crystals:Vec::new()};
    let obsidian=default_state(&assets.transforms,"minecraft:obsidian")?;
    let air=default_state(&assets.transforms,"minecraft:air")?;
    let mut bars=BTreeMap::<[bool;4],u32>::new();
    for s in end_spikes(seed)?{
        for z in s.center_z-s.radius..=s.center_z+s.radius{
            for y in END_DIMENSION_MIN_Y..=s.height+10{
                for x in s.center_x-s.radius..=s.center_x+s.radius{
                    let p=[x,y,z];if !clip.contains(p){continue;}
                    let inside=(x-s.center_x).pow(2)+(z-s.center_z).pow(2)<=s.radius*s.radius+1;
                    if inside&&y<s.height{out.blocks.push(BlockPlacement{position:p,state:obsidian,operation:BlockPlanOperation::Set});}
                    else if y>65{out.blocks.push(BlockPlacement{position:p,state:air,operation:BlockPlanOperation::Set});}
                }
            }
        }
        if s.guarded{
            for x in -2i32..=2{for z in -2i32..=2{for y in 0..=3{
                let p=[s.center_x+x,s.height+y,s.center_z+z];if !clip.contains(p){continue;}
                let a=x.abs()==2;let b=z.abs()==2;let roof=y==3;
                if !a&&!b&&!roof{continue;}
                let north_south=a||roof;let west_east=b||roof;
                let sides=[north_south&&z!=-2,north_south&&z!=2,west_east&&x!=-2,west_east&&x!=2];
                let state=if let Some(&state)=bars.get(&sides){state}else{
                    let bool_str=|v:bool|if v{"true"}else{"false"};
                    let state=state_with(&assets.transforms,"minecraft:iron_bars",&[
                        ("north",bool_str(sides[0])),("south",bool_str(sides[1])),("west",bool_str(sides[2])),("east",bool_str(sides[3]))])?;
                    bars.insert(sides,state);state
                };
                out.blocks.push(BlockPlacement{position:p,state,operation:BlockPlanOperation::Set});
            }}}
        }
        let pedestal=[s.center_x,s.height,s.center_z];
        if clip.contains(pedestal){out.crystals.push(EndCrystalPlacement{position:[f64::from(s.center_x)+0.5,f64::from(s.height+1),f64::from(s.center_z)+0.5],pedestal});}
    }
    Ok(out)
}

/// EndPodiumFeature exact radius and ordered block operations; active
/// fountain preserves conditional drop-previous semantics as an operation.
pub fn plan_end_podium(assets:&WorldgenAssets,base_y:i32,active:bool,clip:ChunkClip)->GenerationResult<Vec<BlockPlacement>>{
    plan_end_podium_at(assets,[0,base_y,0],active,clip)
}
pub fn plan_end_podium_at(assets:&WorldgenAssets,center:[i32;3],active:bool,clip:ChunkClip)->GenerationResult<Vec<BlockPlacement>>{
    end_settings(assets)?;
    let [cx,base_y,cz]=center;
    add(cx,-4)?;add(cx,4)?;add(cz,-4)?;add(cz,4)?;
    let config=feature(assets,if active{"minecraft:end_podium_active"}else{"minecraft:end_podium_inactive"})?;
    require(config.get("type").and_then(Value::as_str)==Some("minecraft:end_podium")
        &&config.get("active").and_then(Value::as_bool).unwrap_or(false)==active,"official End podium configuration")?;
    require(clip.min_y==END_DIMENSION_MIN_Y&&clip.max_y_exclusive==END_DIMENSION_MIN_Y+END_DIMENSION_HEIGHT
        &&base_y>clip.min_y&&base_y<clip.max_y_exclusive-3,"End podium physical dimension bounds")?;
    let bedrock=default_state(&assets.transforms,"minecraft:bedrock")?;
    let stone=default_state(&assets.transforms,"minecraft:end_stone")?;
    let air=default_state(&assets.transforms,"minecraft:air")?;
    let portal=default_state(&assets.transforms,"minecraft:end_portal")?;
    let mode=if active{BlockPlanOperation::DropPreviousIfDifferentThenSet}else{BlockPlanOperation::Set};
    let mut out=Vec::new();
    let mut push=|position,state,operation|{if clip.contains(position){out.push(BlockPlacement{position,state,operation});}};
    for z in -4i32..=4{for y in -1i32..=32{for x in -4i32..=4{
        let distance=x*x+y*y+z*z;
        if distance>=13{continue;}
        let inner=distance<=6;let p=[add(cx,x)?,add(base_y,y)?,add(cz,z)?];
        if y<0{if inner{push(p,bedrock,BlockPlanOperation::Set);}else{push(p,stone,mode);}}
        else if y>0{push(p,air,mode);}
        else if !inner{push(p,bedrock,BlockPlanOperation::Set);}
        else if active{push(p,portal,mode);}else{push(p,air,BlockPlanOperation::Set);}
    }}}
    for y in 0..4{push([cx,add(base_y,y)?,cz],bedrock,BlockPlanOperation::Set);}
    for(x,z,direction)in[(0,-1,"north"),(1,0,"east"),(0,1,"south"),(-1,0,"west")]{
        let torch=state_with(&assets.transforms,"minecraft:wall_torch",&[("facing",direction)])?;
        push([add(cx,x)?,add(base_y,2)?,add(cz,z)?],torch,BlockPlanOperation::Set);
    }
    Ok(out)
}

#[derive(Debug,Clone)]
struct SpawnTarget{parameters:BTreeMap<String,(i64,i64)>}
fn quantized(v:&Value)->GenerationResult<i64>{
    let number=v.as_f64().ok_or_else(||invalid("spawn target parameter not numeric"))?as f32;
    require(number.is_finite()&&number.abs()<=20.0,"invalid spawn target parameter")?;
    Ok(quantize_climate_coordinate(number))
}
fn spawn_targets(settings:&NoiseSettings)->GenerationResult<Vec<SpawnTarget>>{
    require(!settings.spawn_target.is_empty()&&settings.spawn_target.len()<=64,"no or excessive spawn target points")?;
    settings.spawn_target.iter().map(|target|{
        let object=target.as_object().ok_or_else(||invalid("spawn target point object"))?;
        require(!object.is_empty()&&object.len()<=64,"spawn target density count")?;
        let mut parameters=BTreeMap::new();
        for(name,value)in object{
            require(name.starts_with("minecraft:")&&name.len()<=256,"spawn density reference")?;
            let (lo,hi)=if let Some(list)=value.as_array(){
                require(list.len()==2,"spawn parameter range arity")?;(quantized(&list[0])?,quantized(&list[1])?)
            }else{let n=quantized(value)?;(n,n)};
            require(lo<=hi,"spawn target parameter range inverted")?;
            parameters.insert(name.clone(),(lo,hi));
        }
        Ok(SpawnTarget{parameters})
    }).collect()
}
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub struct NoiseSpawnSuggestion{pub x:i32,pub z:i32,pub fitness:i64}
#[derive(Debug,Clone,Copy)]
pub struct SpawnColumn{pub min_y:i32,pub max_y_exclusive:i32,pub motion_blocking:i32,pub world_surface:i32,pub ocean_floor:i32,
    pub ceiling_generator_spawn_height:Option<i32>}
#[derive(Debug,Clone,Copy)]
pub struct SpawnBlockGeometry{pub fluid_empty:bool,pub full_upward_collision_face:bool}
/// 26.3 uses NoiseSpawnFinder + SpawnTargetPoint, then
/// MinecraftServer.setInitialSpawn's 11x11 search with PlayerSpawnFinder.
/// Native density and collision samples are explicit; no fabricated
/// safe height when there is no acceptable generated surface.
pub struct WorldSpawnFinder;
impl WorldSpawnFinder{
    pub fn noise_suggestion(settings:&NoiseSettings,mut sample:impl FnMut(&str,i32,i32,i32)->GenerationResult<f32>)->GenerationResult<NoiseSpawnSuggestion>{
        let targets=spawn_targets(settings)?;
        let evaluate=|sample:&mut dyn FnMut(&str,i32,i32,i32)->GenerationResult<f32>,x:i32,z:i32|->GenerationResult<NoiseSpawnSuggestion>{
            let (sx,sz)=(x.div_euclid(4)*4,z.div_euclid(4)*4);
            let mut best=i64::MAX;
            for target in &targets{
                let mut sum=0i64;
                for(name,&(lo,hi))in &target.parameters{
                    let f=sample(name,sx,0,sz)?;
                    require(f.is_finite(),"nonfinite spawn density sample")?;
                    let q=quantize_climate_coordinate(f);
                    let hi_dist=q.checked_sub(hi).ok_or(DimensionStructureError::Overflow)?;
                    let lo_dist=lo.checked_sub(q).ok_or(DimensionStructureError::Overflow)?;
                    let d=hi_dist.max(lo_dist).max(0);
                    sum=sum.checked_add(d.checked_mul(d).ok_or(DimensionStructureError::Overflow)?).ok_or(DimensionStructureError::Overflow)?;
                }
                best=best.min(sum);
            }
            let radius=i64::from(x).pow(2)+i64::from(z).pow(2);
            let fitness=best.checked_mul(2048*2048).and_then(|v|v.checked_add(radius)).ok_or(DimensionStructureError::Overflow)?;
            Ok(NoiseSpawnSuggestion{x,z,fitness})
        };
        let mut best=evaluate(&mut sample,0,0)?;
        for(limit,step)in[(2048.0f32,512.0f32),(512.0,32.0)]{
            let(origin_x,origin_z)=(best.x,best.z);
            let mut angle=0.0f32;let mut radius=step;
            while radius<=limit{
                let x=add(origin_x,(f64::from(angle).sin()*f64::from(radius))as i32)?;
                let z=add(origin_z,(f64::from(angle).cos()*f64::from(radius))as i32)?;
                let result=evaluate(&mut sample,x,z)?;
                if result.fitness<best.fitness{best=result;}
                angle+=step/radius;
                if f64::from(angle)>std::f64::consts::TAU{angle=0.0;radius+=step;}
            }
        }
        Ok(best)
    }
    pub fn find_spawn(suggestion:NoiseSpawnSuggestion,mut column:impl FnMut(i32,i32)->GenerationResult<SpawnColumn>,
        mut block:impl FnMut(i32,i32,i32)->GenerationResult<SpawnBlockGeometry>)->GenerationResult<Option<[i32;3]>>{
        let(origin_x,origin_z)=(suggestion.x.div_euclid(16),suggestion.z.div_euclid(16));
        let(mut dx,mut dz,mut sx,mut sz)=(0i32,0i32,0i32,-1i32);
        for _ in 0..121{
            if (-5..=5).contains(&dx)&&(-5..=5).contains(&dz){
                let x=chunk_min(add(origin_x,dx)?)?;let z=chunk_min(add(origin_z,dz)?)?;
                for bx in x..=add(x,15)?{for bz in z..=add(z,15)?{
                    let s=column(bx,bz)?;
                    require(s.min_y<s.max_y_exclusive&&i64::from(s.max_y_exclusive)-i64::from(s.min_y)<=4096,"spawn column bounds")?;
                    let start=s.ceiling_generator_spawn_height.unwrap_or(s.motion_blocking);
                    if start<s.min_y{continue;}
                    if s.world_surface<=start&&s.world_surface>s.ocean_floor{continue;}
                    require(start<s.max_y_exclusive,"spawn height outside column")?;
                    for y in (s.min_y..=add(start,1)?).rev(){
                        let g=block(bx,y,bz)?;
                        if !g.fluid_empty{break;}
                        if g.full_upward_collision_face{return Ok(Some([bx,add(y,1)?,bz]));}
                    }
                }}
            }
            if dx==dz||(dx<0&&dx== -dz)||(dx>0&&dx==1-dz){
                let last=sx;sx= -sz;sz=last;
            }
            dx+=sx;dz+=sz;
        }
        Ok(None)
    }
}

#[derive(Debug,Clone)]
pub struct CreatureSpawnEntry{pub entity:String,pub weight:u32,pub min_count:u32,pub max_count:u32,pub uniform:bool}
#[derive(Debug,Clone)]
pub struct CreatureSpawnTable{pub probability:f32,pub entries:Vec<CreatureSpawnEntry>}
#[derive(Debug,Clone)]
pub struct FirstCreatureGroup{pub entity:String,pub count:u32,pub origin_x:i32,pub origin_z:i32,
    /// Actual RNG state before native placement attempts. Subsequent group
    /// selection depends on owner placement outcomes and consumed draws.
    pub continuation:LegacyWorldgenRandom}
pub struct InitialMobSpawner;
impl InitialMobSpawner{
    pub fn creature_table(assets:&WorldgenAssets,biome:&str)->GenerationResult<CreatureSpawnTable>{
        let definition=assets.biomes.get(biome).ok_or_else(||DimensionStructureError::MissingAsset(biome.to_owned()))?;
        let attributes=definition.attributes.as_object().ok_or_else(||invalid("biome attributes object"))?;
        let natural=attributes.get("minecraft:gameplay/natural_mob_spawns").and_then(Value::as_object)
            .ok_or_else(||invalid("missing natural mob spawn attribute"))?;
        require(natural.get("modifier").and_then(Value::as_str)==Some("overlay"),"unexpected natural spawn modifier")?;
        let category=natural.get("argument").and_then(|v|v.get("spawns_by_category")).and_then(Value::as_object)
            .ok_or_else(||invalid("invalid natural spawn category map"))?;
        let probability=if let Some(value)=attributes.get("minecraft:gameplay/creature_world_gen_spawn_probability"){
            value.as_f64().ok_or_else(||invalid("unexpected creature spawn probability modifier"))?as f32
        }else{0.1};
        require(probability.is_finite()&&(0.0..1.0).contains(&probability),"invalid creature spawn probability")?;
        let mut entries=Vec::new();
        if let Some(creature)=category.get("creature"){
            let rows=creature.as_array().ok_or_else(||invalid("creature spawn list"))?;
            require(rows.len()<=1024,"creature spawn list cap")?;
            let positive=|v:&Value|v.as_u64().and_then(|n|u32::try_from(n).ok()).filter(|&n|n>0&&n<=i32::MAX as u32)
                .ok_or_else(||invalid("creature weight/count must be positive Java int"));
            for row in rows{
                let entity=row.get("type").and_then(Value::as_str).ok_or_else(||invalid("creature type"))?;
                require(entity.starts_with("minecraft:")&&entity_type::by_name(entity).is_some(),"creature entity registry ID")?;
                let weight=positive(row.get("weight").ok_or_else(||invalid("creature weight missing"))?)?;
                let count=row.get("count").ok_or_else(||invalid("creature group count missing"))?;
                let (lo,hi,uniform)=if let Some(object)=count.as_object(){
                    require(object.get("type").and_then(Value::as_str)==Some("minecraft:uniform"),"creature group provider not uniform")?;
                    (positive(object.get("min_inclusive").ok_or_else(||invalid("creature min count"))?)?,
                    positive(object.get("max_inclusive").ok_or_else(||invalid("creature max count"))?)?,true)
                }else{let n=positive(count)?;(n,n,false)};
                require(lo<=hi&&hi<=1024,"creature group bounds")?;
                entries.push(CreatureSpawnEntry{entity:entity.to_owned(),weight,min_count:lo,max_count:hi,uniform});
            }
        }
        Ok(CreatureSpawnTable{probability,entries})
    }
    /// Actual first-group draw, not a fabricated entity list. Dynamic
    /// environment overlays and collision/placement/entity finalization are
    /// required for actual spawned mobs and the subsequent RNG sequence.
    pub fn first_group(assets:&WorldgenAssets,settings:&NoiseSettings,seed:i64,cx:i32,cz:i32,biome:&str,
        spawn_mobs:bool)->GenerationResult<Option<FirstCreatureGroup>>{
        if settings.disable_mob_generation||!spawn_mobs{return Ok(None);}
        let table=Self::creature_table(assets,biome)?;
        if table.entries.is_empty(){return Ok(None);}
        let mut rng=LegacyWorldgenRandom::for_decoration(seed,cx,cz)?;
        if rng.next_float()>=table.probability{return Ok(None);}
        let total=table.entries.iter().try_fold(0u32,|a,e|a.checked_add(e.weight).ok_or(DimensionStructureError::Overflow))?;
        let mut choice=rng.next_int(total)?;
        for e in table.entries{
            if choice>=e.weight{choice-=e.weight;continue;}
            let count=if e.uniform{e.min_count+rng.next_int(e.max_count-e.min_count+1)?}else{e.min_count};
            let origin_x=add(chunk_min(cx)?,rng.next_int(16)?as i32)?;
            let origin_z=add(chunk_min(cz)?,rng.next_int(16)?as i32)?;
            return Ok(Some(FirstCreatureGroup{entity:e.entity,count,origin_x,origin_z,continuation:rng}));
        }
        Err(invalid("weighted creature table exhausted"))
    }
}

/// Read a real terrain block plus its engine's isSolidRender property.
/// A numeric default-state approximation is insufficient for reorientation.
#[derive(Debug,Clone,Copy)]
pub struct StructureTerrainBlock{pub state:u32,pub solid_render:bool}
#[derive(Debug)]
pub struct BuriedTreasureChest{pub position:[i32;3],pub state:u32}
impl BuriedTreasureChest{
    pub const LOOT_TABLE:&'static str="minecraft:chests/buried_treasure";
    /// Invoke only after the native createChest operation created its new
    /// ChestBlockEntity, using the live structure decoration RNG's nextLong.
    /// Existing/incorrect block entities must never consume the loot draw.
    pub fn stamp_created_chest(&self,nbt:&mut NbtCompound,next_long:impl FnOnce()->i64)->GenerationResult<()>{
        require(nbt.get_str("id")==Some("minecraft:chest")
            &&nbt.get_int("x")==Some(self.position[0])&&nbt.get_int("y")==Some(self.position[1])
            &&nbt.get_int("z")==Some(self.position[2]),"new native chest block entity identity")?;
        require(nbt.get("LootTable").is_none()&&nbt.get("LootTableSeed").is_none(),"chest loot already assigned")?;
        use arrow_protocol::nbt::NbtTag;
        require(nbt.get("Items").is_none_or(|v|matches!(v,NbtTag::List(items) if items.is_empty())),
            "refusing loot assignment to nonempty chest")?;
        let seed=next_long();
        nbt.insert("LootTable",NbtTag::String(Self::LOOT_TABLE.to_owned()));
        // RandomizableContainer.trySaveLootTable only emits nonzero seeds.
        if seed!=0{nbt.insert("LootTableSeed",NbtTag::Long(seed));}
        Ok(())
    }
}
#[derive(Debug)]
pub struct BuriedTreasurePlan{pub fills:Vec<BlockPlacement>,pub chest:Option<BuriedTreasureChest>}
fn state_name(transforms:&BlockStateTransforms,id:u32)->GenerationResult<&str>{
    transforms.describe(id).map(|v|v.name.as_str()).ok_or_else(||DimensionStructureError::BlockState(id.to_string()))
}
fn bare_air_or_liquid(name:&str)->bool{
    matches!(name,"minecraft:air"|"minecraft:void_air"|"minecraft:cave_air"|"minecraft:water"|"minecraft:lava")
}
fn shifted(p:[i32;3],delta:[i32;3])->GenerationResult<[i32;3]>{
    Ok([add(p[0],delta[0])?,add(p[1],delta[1])?,add(p[2],delta[2])?])
}
/// BuriedTreasureStructure.generatePieces anchor (9,90,9), followed by
/// BuriedTreasurePiece.postProcess's real OCEAN_FLOOR_WG downward scan,
/// exact five support types, Direction.values fill order and chest facing.
/// This plans an already selected structure start; the structure-set
/// frequency/biome gate and authoritative block writes are not inferred.
pub fn plan_buried_treasure(assets:&WorldgenAssets,clip:ChunkClip,ocean_floor_wg:i32,
    mut read:impl FnMut([i32;3])->GenerationResult<StructureTerrainBlock>)->GenerationResult<Option<BuriedTreasurePlan>>{
    require(clip.min_y<clip.max_y_exclusive&&i64::from(clip.max_y_exclusive)-i64::from(clip.min_y)<=4096
        &&ocean_floor_wg>=clip.min_y&&ocean_floor_wg<clip.max_y_exclusive,"buried treasure heightmap bounds")?;
    let x=add(chunk_min(clip.x)?,9)?;let z=add(chunk_min(clip.z)?,9)?;
    for y in (add(clip.min_y,1)?..=ocean_floor_wg).rev(){
        let p=[x,y,z];let current=read(p)?;let below=read([x,y-1,z])?;
        let support=state_name(&assets.transforms,below.state)?;
        if !matches!(support,"minecraft:sandstone"|"minecraft:stone"|"minecraft:andesite"|"minecraft:granite"|"minecraft:diorite"){continue;}
        let original_name=state_name(&assets.transforms,current.state)?;
        let replacement=if bare_air_or_liquid(original_name){StructureTerrainBlock{
            state:default_state(&assets.transforms,"minecraft:sand")?,solid_render:true}}
            else{current};
        let mut staged=BTreeMap::<[i32;3],StructureTerrainBlock>::new();
        let mut fills=Vec::new();
        for (i,d) in [[0,-1,0],[0,1,0],[0,0,-1],[0,0,1],[-1,0,0],[1,0,0]].into_iter().enumerate(){
            let neighbor=shifted(p,d)?;
            let present=if let Some(&v)=staged.get(&neighbor){v}else{read(neighbor)?};
            if !bare_air_or_liquid(state_name(&assets.transforms,present.state)?){continue;}
            let under=shifted(neighbor,[0,-1,0])?;
            let under=if let Some(&v)=staged.get(&under){v}else{read(under)?};
            let fill=if bare_air_or_liquid(state_name(&assets.transforms,under.state)?)&&i!=1{below}else{replacement};
            require(clip.contains(neighbor),"buried treasure fill outside target chunk/height")?;
            staged.insert(neighbor,fill);
            fills.push(BlockPlacement{position:neighbor,state:fill.state,operation:BlockPlanOperation::Set});
        }
        if original_name=="minecraft:chest"{return Ok(Some(BuriedTreasurePlan{fills,chest:None}));}
        const DIRECTIONS:[([i32;3],&str);4]=[([0,0,-1],"north"),([1,0,0],"east"),([0,0,1],"south"),([-1,0,0],"west")];
        let default=default_state(&assets.transforms,"minecraft:chest")?;
        let default_facing=assets.transforms.describe(default).and_then(|v|v.properties.get("facing"))
            .ok_or_else(||invalid("chest default facing"))?;
        let mut facing=DIRECTIONS.iter().position(|(_,name)|*name==default_facing.as_str()).ok_or_else(||invalid("chest facing registry"))?;
        let sample_neighbor=|index:usize,read:&mut dyn FnMut([i32;3])->GenerationResult<StructureTerrainBlock>|->GenerationResult<StructureTerrainBlock>{
            let q=shifted(p,DIRECTIONS[index].0)?;
            if let Some(&v)=staged.get(&q){Ok(v)}else{read(q)}
        };
        let mut only_solid=None;let mut chest_adjacent=false;
        for index in 0..4{
            let v=sample_neighbor(index,&mut read)?;
            if state_name(&assets.transforms,v.state)?=="minecraft:chest"{chest_adjacent=true;break;}
            if v.solid_render{
                if only_solid.is_some(){only_solid=None;break;}
                only_solid=Some(index);
            }
        }
        if !chest_adjacent{
            if let Some(index)=only_solid{facing=(index+2)%4;}
            else{
                if sample_neighbor(facing,&mut read)?.solid_render{facing=(facing+2)%4;}
                if sample_neighbor(facing,&mut read)?.solid_render{facing=(facing+1)%4;}
                if sample_neighbor(facing,&mut read)?.solid_render{facing=(facing+2)%4;}
            }
        }
        let state=state_with(&assets.transforms,"minecraft:chest",&[("facing",DIRECTIONS[facing].1)])?;
        return Ok(Some(BuriedTreasurePlan{fills,chest:Some(BuriedTreasureChest{position:p,state})}));
    }
    Ok(None)
}


/// Physical Nether/End column geometry from the pinned dimension_type
/// records, distinct from the 128-high density router. This is the checked
/// block/biome postimage container, not an invented terrain producer.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum DimensionKind{Nether,End}
impl DimensionKind{
    pub const fn min_y(self)->i32{0}
    pub const fn height(self)->i32{256}
    pub const fn noise_height(self)->i32{128}
    pub const fn biome_ids(self)->&'static [&'static str]{
        match self{
            Self::Nether=>&NetherBiomeSampler::NAMES,
            Self::End=>&["minecraft:the_end","minecraft:end_highlands","minecraft:end_midlands","minecraft:end_barrens","minecraft:small_end_islands"],
        }
    }
}
#[derive(Debug,Clone)]
pub struct DimensionSection{blocks:Vec<u32>}
#[derive(Debug,Clone)]
pub struct DimensionBiomeSection{quart_biomes:Vec<String>}
#[derive(Debug,Clone)]
pub struct DimensionChunk{
    kind:DimensionKind,chunk_x:i32,chunk_z:i32,min_y:i32,height:i32,
    sections:Vec<DimensionSection>,biomes:Vec<DimensionBiomeSection>,
    end_crystals:Vec<EndCrystalPlacement>,
}
impl DimensionChunk{
    /// Require complete caller-produced physical data. No omitted section
    /// means fake air, no default biome is silently assigned.
    pub fn from_postimage(assets:&WorldgenAssets,kind:DimensionKind,cx:i32,cz:i32,sections:Vec<Vec<u32>>,
        biomes:Vec<Vec<String>>)->GenerationResult<Self>{
        match kind{
            DimensionKind::Nether=>{nether_settings(assets)?;}
            DimensionKind::End=>{end_settings(assets)?;}
        }
        ChunkClip::new(cx,cz,kind.min_y(),kind.min_y()+kind.height())?;
        let count=(kind.height()/16)as usize;
        require(sections.len()==count&&biomes.len()==count,"incomplete physical dimension postimage")?;
        for section in &sections{
            require(section.len()==4096,"physical block section volume")?;
            require(section.iter().all(|&v|assets.transforms.describe(v).is_some()),"unknown postimage block state")?;
        }
        for section in &biomes{
            require(section.len()==64,"physical biome section volume")?;
            require(section.iter().all(|v|kind.biome_ids().contains(&v.as_str())&&assets.biomes.contains_key(v)),"biome outside physical dimension registry")?;
        }
        Ok(Self{kind,chunk_x:cx,chunk_z:cz,min_y:kind.min_y(),height:kind.height(),
            sections:sections.into_iter().map(|blocks|DimensionSection{blocks}).collect(),
            biomes:biomes.into_iter().map(|quart_biomes|DimensionBiomeSection{quart_biomes}).collect(),end_crystals:Vec::new()})
    }
    pub fn kind(&self)->DimensionKind{self.kind}
    pub fn chunk(&self)->(i32,i32){(self.chunk_x,self.chunk_z)}
    pub fn min_y(&self)->i32{self.min_y}
    pub fn height(&self)->i32{self.height}
    /// One intent per selected spike center in this chunk. The owner must
    /// create the native entity before consuming the rotation draw or
    /// applying the footprint's final bedrock/fire blocks.
    pub fn end_crystal_intents(&self)->&[EndCrystalPlacement]{&self.end_crystals}
    pub fn block_section(&self,index:usize)->Option<&[u32]>{self.sections.get(index).map(|v|v.blocks.as_slice())}
    pub fn biome_section(&self,index:usize)->Option<&[String]>{self.biomes.get(index).map(|v|v.quart_biomes.as_slice())}
    fn block_slot(&self,p:[i32;3])->GenerationResult<(usize,usize)>{
        let clip=ChunkClip::new(self.chunk_x,self.chunk_z,self.min_y,self.min_y+self.height)?;
        require(clip.contains(p),"block outside physical dimension chunk")?;
        let local_y=(p[1]-self.min_y)as usize;
        let index=crate::types::section_block_index(p[0].rem_euclid(16)as usize,local_y%16,p[2].rem_euclid(16)as usize);
        Ok((local_y/16,index))
    }
    pub fn block(&self,p:[i32;3])->GenerationResult<u32>{
        let(section,index)=self.block_slot(p)?;Ok(self.sections[section].blocks[index])
    }
    /// Apply only static Set operations to an owned block/biome postimage.
    /// All entries are validated first. This is not an entity/BE/world
    /// mutation; operations requiring native drop effects cannot be applied.
    pub fn apply_static_block_plan(&mut self,assets:&WorldgenAssets,writes:&[BlockPlacement])->GenerationResult<()>{
        require(writes.len()<=262_144,"chunk feature operation limit")?;
        let mut slots=Vec::with_capacity(writes.len());
        for write in writes{
            require(write.operation==BlockPlanOperation::Set,"drop-effect operation requires native owner")?;
            require(assets.transforms.describe(write.state).is_some(),"unknown planned block state")?;
            let(section,index)=self.block_slot(write.position)?;slots.push((section,index,write.state));
        }
        for(section,index,state)in slots{self.sections[section].blocks[index]=state;}
        Ok(())
    }
}

impl LegacyWorldgenRandom{
    /// Structure.GenerationContext.makeRandom uses LegacyRandomSource(0)
    /// followed by setLargeFeatureSeed(seed, CHUNK x, CHUNK z).
    pub fn for_structure(seed:i64,cx:i32,cz:i32)->Self{
        let mut rng=Self::from_seed(seed);let a=rng.next_long();let b=rng.next_long();
        Self::from_seed(i64::from(cx).wrapping_mul(a)^i64::from(cz).wrapping_mul(b)^seed)
    }
    pub fn next_double(&mut self)->f64{
        let high=u64::from(self.next_bits(26));let low=u64::from(self.next_bits(27));
        ((high<<27)|low)as f64*(1.0/9_007_199_254_740_992.0)
    }
    pub fn next_rotation(&mut self)->GenerationResult<BlockRotation>{
        Ok([BlockRotation::None,BlockRotation::Clockwise90,BlockRotation::Clockwise180,BlockRotation::Counterclockwise90]
            [self.next_int(4)?as usize])
    }
    pub fn next_between(&mut self,min:i32,max:i32)->GenerationResult<i32>{
        require(min<=max,"invalid inclusive random range")?;
        let width=(i64::from(max)-i64::from(min)+1).try_into().map_err(|_|DimensionStructureError::Overflow)?;
        add(min,self.next_int(width)?as i32)
    }
}
/// Mth.getSeed(BlockPos), used by StructurePlaceSettings.getRandom when
/// no explicit RNG is stored in the settings.
fn template_position_seed(p:[i32;3])->i64{
    let l=i64::from(p[0].wrapping_mul(3_129_871))^i64::from(p[2]).wrapping_mul(116_129_781)^i64::from(p[1]);
    l.wrapping_mul(l).wrapping_mul(42_317_861).wrapping_add(l.wrapping_mul(11))>>16
}
fn palette_at(assets:&WorldgenAssets,id:&str,origin:[i32;3])->GenerationResult<usize>{
    let t=assets.templates.get(id)?;
    let bound=u32::try_from(t.palettes.len()).map_err(|_|DimensionStructureError::Overflow)?;
    Ok(LegacyWorldgenRandom::from_seed(template_position_seed(origin)).next_int(bound)?as usize)
}
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum StructureHeightmap{WorldSurfaceWg,OceanFloorWg,MotionBlockingNoLeaves}
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum TemplateLiquidMode{IgnoreWaterlogging,ApplyNativeWaterlogging}
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum TemplateIgnoreMode{StructureBlock,StructureAndAir}
#[derive(Debug,Clone)]
pub struct TemplatePiecePlan{
    pub template:String,pub transform:TemplateTransform,pub palette:usize,
    pub ignore:TemplateIgnoreMode,pub liquid:TemplateLiquidMode,
}
fn make_template_piece(assets:&WorldgenAssets,id:&str,transform:TemplateTransform,
    ignore:TemplateIgnoreMode,liquid:TemplateLiquidMode)->GenerationResult<TemplatePiecePlan>{
    Ok(TemplatePiecePlan{template:id.to_owned(),transform,palette:palette_at(assets,id,transform.origin)?,ignore,liquid})
}
#[derive(Debug,Clone)]
pub struct LootAssignment{pub position:[i32;3],pub loot_table:&'static str}
/// A real DATA marker requests a loot seed only when the owner observes
/// a new/eligible native randomizable container. Raw template/chest state
/// is retained. No RNG draw or receipt is fabricated during projection.
impl LootAssignment{
    pub fn stamp_created_chest(&self,nbt:&mut NbtCompound,next_long:impl FnOnce()->i64)->GenerationResult<()>{
        require(nbt.get_str("id")==Some("minecraft:chest")&&nbt.get_int("x")==Some(self.position[0])
            &&nbt.get_int("y")==Some(self.position[1])&&nbt.get_int("z")==Some(self.position[2]),"new native chest identity")?;
        use arrow_protocol::nbt::NbtTag;
        require(nbt.get("LootTable").is_none()&&nbt.get("LootTableSeed").is_none()
            &&nbt.get("Items").is_none_or(|v|matches!(v,NbtTag::List(items)if items.is_empty())),"loot already assigned or chest not empty")?;
        let seed=next_long();nbt.insert("LootTable",NbtTag::String(self.loot_table.to_owned()));
        if seed!=0{nbt.insert("LootTableSeed",NbtTag::Long(seed));}
        Ok(())
    }
}
#[derive(Debug,Clone,Copy)]
pub struct ConditionalSnowCap{pub position:[i32;3],pub below:[i32;3],pub snow_state:u32}
#[derive(Debug)]
pub struct ProcessedTemplatePiece{
    pub piece:TemplatePiecePlan,pub blocks:Vec<ProjectedTemplateBlock>,pub entities:Vec<ProjectedTemplateEntity>,
    pub marker_writes:Vec<BlockPlacement>,pub loot:Vec<LootAssignment>,pub snow_cap:Option<ConditionalSnowCap>,
}
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
enum DataMarkerFamily{Igloo,Shipwreck}
/// Actual BlockIgnoreProcessor for igloo/shipwreck and DATA marker actions.
/// Native waterlogging, entity creation/finalization, BE insertion and
/// successful placement remain separate owner operations.
fn project_known_template(assets:&WorldgenAssets,piece:TemplatePiecePlan,family:DataMarkerFamily,
    clip:ChunkClip)->GenerationResult<ProcessedTemplatePiece>{
    let raw=project_template_chunk(assets,&piece.template,piece.palette,piece.transform,clip)?;
    let mut out=ProcessedTemplatePiece{piece,blocks:Vec::new(),entities:raw.entities,marker_writes:Vec::new(),loot:Vec::new(),snow_cap:None};
    for b in raw.blocks{
        let name=state_name(&assets.transforms,b.state)?;
        if name=="minecraft:structure_block"{
            let nbt=b.nbt.as_ref().ok_or_else(||invalid("missing official DATA marker NBT"))?;
            if nbt.get_str("mode")!=Some("DATA"){continue;}
            let marker=nbt.get_str("metadata").ok_or_else(||invalid("missing official DATA marker metadata"))?;
            let loot=match family{
                DataMarkerFamily::Igloo=>{
                    require(marker=="chest","unexpected igloo DATA marker")?;
                    let air=default_state(&assets.transforms,"minecraft:air")?;
                    out.marker_writes.push(BlockPlacement{position:b.position,state:air,operation:BlockPlanOperation::Set});
                    "minecraft:chests/igloo_chest"
                }
                DataMarkerFamily::Shipwreck=>{
                    if marker=="map_chest"{"minecraft:chests/shipwreck_map"}
                    else if marker=="treasure_chest"{"minecraft:chests/shipwreck_treasure"}
                    else if marker=="supply_chest"{"minecraft:chests/shipwreck_supply"}
                    else{return Err(invalid("unexpected shipwreck DATA marker"));}
                }
            };
            let position=shifted(b.position,[0,-1,0])?;
            require(clip.contains(position),"DATA marker chest crosses owner clip")?;
            out.loot.push(LootAssignment{position,loot_table:loot});
            continue;
        }
        if out.piece.ignore==TemplateIgnoreMode::StructureAndAir&&name=="minecraft:air"{continue;}
        out.blocks.push(b);
    }
    if family==DataMarkerFamily::Igloo&&out.piece.template=="minecraft:igloo/top"{
        let p=out.piece.transform.block([3,0,5])?;
        if clip.contains(p){out.snow_cap=Some(ConditionalSnowCap{position:p,below:shifted(p,[0,-1,0])?,
            snow_state:default_state(&assets.transforms,"minecraft:snow_block")?});}
    }
    Ok(out)
}


fn structure_definition<'a>(assets:&'a WorldgenAssets,id:&str,kind:&str)->GenerationResult<&'a crate::worldgen::StructureDefinition>{
    let definition=assets.structures.get(id).ok_or_else(||DimensionStructureError::MissingAsset(id.to_owned()))?;
    require(definition.kind==kind,"structure definition type mismatch")?;
    Ok(definition)
}
/// Vanilla IglooStructure + IglooPieces layout. A selected chunk starts at
/// y=90, random rotation, 50% basement, 4..=11 units of three blocks,
/// bottom then middle segments then top. All transforms use actual NBT
/// templates and per-template native ground-height sample anchors.
#[derive(Debug,Clone)]
pub struct IglooStart{anchor:[i32;3],rotation:BlockRotation,basement_units:Option<i32>}
impl IglooStart{
    pub fn selected_start(assets:&WorldgenAssets,seed:i64,cx:i32,cz:i32)->GenerationResult<Self>{
        structure_definition(assets,"minecraft:igloo","minecraft:igloo")?;
        let mut rng=LegacyWorldgenRandom::for_structure(seed,cx,cz);
        let rotation=rng.next_rotation()?;
        let basement_units=if rng.next_double()<0.5{Some(4+rng.next_int(8)?as i32)}else{None};
        Ok(Self{anchor:[chunk_min(cx)?,90,chunk_min(cz)?],rotation,basement_units})
    }
    pub fn basement_units(&self)->Option<i32>{self.basement_units}
    /// IglooPiece.postProcess temporarily moves each piece by surface-91.
    /// Sample the actual WORLD_SURFACE_WG at its transformed common-point
    /// position, not a guessed constant terrain height.
    pub fn adjust_pieces(&self,assets:&WorldgenAssets,mut height:impl FnMut(StructureHeightmap,i32,i32)->GenerationResult<i32>)
        ->GenerationResult<Vec<TemplatePiecePlan>>{
        let mut out=Vec::new();
        let mut piece=|id:&str,pivot:[i32;3],offset:[i32;3],down:i32|->GenerationResult<()>{
            let origin=shifted(self.anchor,[offset[0],offset[1]-down,offset[2]])?;
            let mut transform=TemplateTransform{origin,pivot,mirror:BlockMirror::None,rotation:self.rotation};
            let p=transform.block([3-offset[0],0,-offset[2]])?;
            let surface=height(StructureHeightmap::WorldSurfaceWg,p[0],p[2])?;
            transform.origin[1]=add(transform.origin[1],add(surface,-91)?)?;
            out.push(make_template_piece(assets,id,transform,TemplateIgnoreMode::StructureBlock,TemplateLiquidMode::IgnoreWaterlogging)?);
            Ok(())
        };
        if let Some(n)=self.basement_units{
            piece("minecraft:igloo/bottom",[3,6,7],[0,-3,-2],n*3)?;
            for i in 0..n-1{piece("minecraft:igloo/middle",[1,3,1],[2,-3,4],i*3)?;}
        }
        piece("minecraft:igloo/top",[3,5,5],[0,0,0],0)?;
        Ok(out)
    }
}
pub fn plan_igloo_piece_chunk(assets:&WorldgenAssets,piece:TemplatePiecePlan,clip:ChunkClip)->GenerationResult<ProcessedTemplatePiece>{
    require(matches!(piece.template.as_str(),"minecraft:igloo/top"|"minecraft:igloo/middle"|"minecraft:igloo/bottom")
        &&piece.ignore==TemplateIgnoreMode::StructureBlock&&piece.liquid==TemplateLiquidMode::IgnoreWaterlogging,"igloo piece placement settings")?;
    project_known_template(assets,piece,DataMarkerFamily::Igloo,clip)
}

/// ShipwreckPieces uses exact ordered 11-entry beached and 20-entry ocean
/// candidate arrays. These are not sorted file names: order affects seeds.
const SHIPWRECK_BEACHED:[&str;11]=["with_mast","sideways_full","sideways_fronthalf","sideways_backhalf",
    "rightsideup_full","rightsideup_fronthalf","rightsideup_backhalf","with_mast_degraded",
    "rightsideup_full_degraded","rightsideup_fronthalf_degraded","rightsideup_backhalf_degraded"];
const SHIPWRECK_OCEAN:[&str;20]=["with_mast","upsidedown_full","upsidedown_fronthalf","upsidedown_backhalf",
    "sideways_full","sideways_fronthalf","sideways_backhalf",
    "rightsideup_full","rightsideup_fronthalf","rightsideup_backhalf","with_mast_degraded",
    "upsidedown_full_degraded","upsidedown_fronthalf_degraded","upsidedown_backhalf_degraded",
    "sideways_full_degraded","sideways_fronthalf_degraded","sideways_backhalf_degraded",
    "rightsideup_full_degraded","rightsideup_fronthalf_degraded","rightsideup_backhalf_degraded"];
#[derive(Debug,Clone)]
pub struct ShipwreckStart{template:String,transform:TemplateTransform,beached:bool}
impl ShipwreckStart{
    pub fn selected_start(assets:&WorldgenAssets,seed:i64,cx:i32,cz:i32,beached:bool)->GenerationResult<Self>{
        let id=if beached{"minecraft:shipwreck_beached"}else{"minecraft:shipwreck"};
        let definition=structure_definition(assets,id,"minecraft:shipwreck")?;
        require(definition.parameters.get("is_beached").and_then(Value::as_bool)==Some(beached),"shipwreck variant mismatch")?;
        let mut rng=LegacyWorldgenRandom::for_structure(seed,cx,cz);let rotation=rng.next_rotation()?;
        let choices:&[&str]=if beached{&SHIPWRECK_BEACHED}else{&SHIPWRECK_OCEAN};
        let template=format!("minecraft:shipwreck/{}",choices[rng.next_int(choices.len()as u32)?as usize]);
        let t=assets.templates.get(&template)?;
        require(t.palettes.len()==8&&t.size.iter().all(|&v|v>0)&&t.size[0]<=32&&t.size[1]<=32,
            "non-pinned or large shipwreck requires native generation-height path")?;
        Ok(Self{template,transform:TemplateTransform{origin:[chunk_min(cx)?,90,chunk_min(cz)?],pivot:[4,0,15],
            mirror:BlockMirror::None,rotation},beached})
    }
    pub fn template(&self)->&str{&self.template}
    /// All 20 pinned shipwreck templates fit the world-gen region by the
    /// native X/Y check. Its postProcess scans the unrotated raw size X/Z
    /// footprint from templatePosition, computes min/mean, adjusts height
    /// ONCE. For beached ships the caller draws nextInt(3) from the actual
    /// structure-decoration RNG, not the structure-start RNG.
    pub fn adjust_piece(&self,assets:&WorldgenAssets,mut height:impl FnMut(StructureHeightmap,i32,i32)->GenerationResult<i32>,
        beached_next_int_3:impl FnOnce()->GenerationResult<u32>)->GenerationResult<TemplatePiecePlan>{
        let t=assets.templates.get(&self.template)?;
        require(t.size.iter().all(|&v|v>0)&&t.size[0]<=32&&t.size[1]<=32&&t.size[2]<=64,"shipwreck footprint")?;
        let size=i64::from(t.size[0])*i64::from(t.size[2]);let mut sum=0i64;let mut min=i32::MAX;
        let map=if self.beached{StructureHeightmap::WorldSurfaceWg}else{StructureHeightmap::OceanFloorWg};
        for z in 0..t.size[2]{for x in 0..t.size[0]{
            let v=height(map,add(self.transform.origin[0],x)?,add(self.transform.origin[2],z)?)?;
            sum=sum.checked_add(i64::from(v)).ok_or(DimensionStructureError::Overflow)?;min=min.min(v);
        }}
        let base=if self.beached{
            let stagger=beached_next_int_3()?;require(stagger<3,"shipwreck postProcess RNG nextInt(3)")?;
            add(add(min,-t.size[1]/2)?,-(stagger as i32))?
        }else{i32::try_from(sum/size).map_err(|_|DimensionStructureError::Overflow)?};
        let mut transform=self.transform;transform.origin[1]=base;
        make_template_piece(assets,&self.template,transform,TemplateIgnoreMode::StructureAndAir,TemplateLiquidMode::ApplyNativeWaterlogging)
    }
}
pub fn plan_shipwreck_piece_chunk(assets:&WorldgenAssets,piece:TemplatePiecePlan,clip:ChunkClip)->GenerationResult<ProcessedTemplatePiece>{
    require(piece.template.starts_with("minecraft:shipwreck/")&&piece.ignore==TemplateIgnoreMode::StructureAndAir
        &&piece.liquid==TemplateLiquidMode::ApplyNativeWaterlogging,"shipwreck piece placement settings")?;
    project_known_template(assets,piece,DataMarkerFamily::Shipwreck,clip)
}


#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum OceanRuinTemperature{Cold,Warm}
#[derive(Debug,Clone)]
pub struct OceanRuinPieceStart{template:String,transform:TemplateTransform,temperature:OceanRuinTemperature,large:bool,integrity:f32}
#[derive(Debug,Clone)]
pub struct OceanRuinStart{pub pieces:Vec<OceanRuinPieceStart>}
fn ruin_add(assets:&WorldgenAssets,out:&mut Vec<OceanRuinPieceStart>,temperature:OceanRuinTemperature,
    transform:TemplateTransform,large:bool,integrity:f32,rng:&mut LegacyWorldgenRandom)->GenerationResult<()>{
    let mut add_piece=|name:String,integrity:f32|->GenerationResult<()>{
        let template=format!("minecraft:underwater_ruin/{name}");
        let t=assets.templates.get(&template)?;
        require(t.palettes.len()==1&&t.size.iter().all(|&v|v>0&&v<=32),"official ocean ruin template shape")?;
        out.push(OceanRuinPieceStart{template,transform,temperature,large,integrity});Ok(())
    };
    match temperature{
        OceanRuinTemperature::Warm=>{
            let name=if large{format!("big_warm_{}",4+rng.next_int(4)?)}else{format!("warm_{}",1+rng.next_int(8)?)};
            add_piece(name,integrity)?;
        }
        OceanRuinTemperature::Cold=>{
            let n=if large{[1,2,3,8][rng.next_int(4)?as usize]}else{1+rng.next_int(8)?};
            let prefix=if large{"big_"}else{""};
            add_piece(format!("{prefix}brick_{n}"),integrity)?;
            add_piece(format!("{prefix}cracked_{n}"),0.7)?;
            add_piece(format!("{prefix}mossy_{n}"),0.5)?;
        }
    }
    Ok(())
}
fn rectangle(a:[i32;3],b:[i32;3])->([i32;2],[i32;2]){
    ([a[0].min(b[0]),a[2].min(b[2])],[a[0].max(b[0]),a[2].max(b[2])])
}
fn intersects(a:([i32;2],[i32;2]),b:([i32;2],[i32;2]))->bool{
    (0..2).all(|i|a.0[i]<=b.1[i]&&b.0[i]<=a.1[i])
}
impl OceanRuinStart{
    /// OceanRuinStructure and OceanRuinPieces: actual registry probabilities,
    /// warm/cold layered templates, exact eight candidate offsets and
    /// four-to-eight cluster draws with main bounding-box exclusion.
    pub fn selected_start(assets:&WorldgenAssets,seed:i64,cx:i32,cz:i32,temperature:OceanRuinTemperature)->GenerationResult<Self>{
        let (id,temp)=match temperature{
            OceanRuinTemperature::Cold=>("minecraft:ocean_ruin_cold","cold"),
            OceanRuinTemperature::Warm=>("minecraft:ocean_ruin_warm","warm"),
        };
        let d=structure_definition(assets,id,"minecraft:ocean_ruin")?;
        require(d.parameters.get("biome_temp").and_then(Value::as_str)==Some(temp),"ocean ruin temperature mismatch")?;
        let probability=|key:&str|->GenerationResult<f32>{
            let v=d.parameters.get(key).and_then(Value::as_f64).ok_or_else(||invalid("ocean ruin probability"))?as f32;
            require(v.is_finite()&&(0.0..=1.0).contains(&v),"ocean ruin probability range")?;Ok(v)
        };
        let large_probability=probability("large_probability")?;
        let cluster_probability=probability("cluster_probability")?;
        let mut rng=LegacyWorldgenRandom::for_structure(seed,cx,cz);
        let origin=[chunk_min(cx)?,90,chunk_min(cz)?];let rotation=rng.next_rotation()?;
        let transform=TemplateTransform{origin,pivot:[0,0,0],mirror:BlockMirror::None,rotation};
        let large=rng.next_float()<=large_probability;
        let mut pieces=Vec::new();
        ruin_add(assets,&mut pieces,temperature,transform,large,if large{0.9}else{0.8},&mut rng)?;
        if large&&rng.next_float()<=cluster_probability{
            let end=transform.block([15,0,15])?;
            let main=rectangle(origin,end);let base=[main.0[0],90,main.0[1]];
            let mut candidates=Vec::with_capacity(8);
            for (bx,xlo,xhi,bz,zlo,zhi) in [
                (-16,1,8,16,1,7),(-16,1,8,0,1,7),(-16,1,8,-16,4,8),
                (0,1,7,16,1,7),(0,1,7,-16,4,6),(16,1,7,16,3,8),
                (16,1,7,0,1,7),(16,1,7,-16,4,8)]{
                let x=bx+rng.next_between(xlo,xhi)?;let z=bz+rng.next_between(zlo,zhi)?;
                candidates.push(shifted(base,[x,0,z])?);
            }
            let attempts=rng.next_between(4,8)?;
            for _ in 0..attempts{
                if candidates.is_empty(){break;}
                let idx=rng.next_int(candidates.len()as u32)?as usize;let origin=candidates.remove(idx);
                let t=TemplateTransform{origin,pivot:[0,0,0],mirror:BlockMirror::None,rotation:rng.next_rotation()?};
                let bounds=rectangle(origin,t.block([5,0,6])?);
                if !intersects(bounds,main){ruin_add(assets,&mut pieces,temperature,t,false,0.8,&mut rng)?;}
            }
        }
        Ok(Self{pieces})
    }
}
/// Native predicates required by OceanRuinPiece.getHeight. Actual ICE and
/// water tags are provided by the generated world owner; no name heuristic.
#[derive(Debug,Clone,Copy)]
pub struct OceanRuinTerrain{pub air:bool,pub fluid_water:bool,pub ice_tag:bool}
#[derive(Debug,Clone)]
pub struct OceanRuinAdjusted{pub piece:TemplatePiecePlan,pub temperature:OceanRuinTemperature,pub large:bool,pub integrity:f32}
impl OceanRuinPieceStart{
    pub fn template(&self)->&str{&self.template}
    /// Exact postProcess origin floor and all-footprint downward scan,
    /// including native minY+1 bound and the X-span threshold.
    pub fn adjust(&self,assets:&WorldgenAssets,min_y:i32,mut height:impl FnMut(StructureHeightmap,i32,i32)->GenerationResult<i32>,
        mut read:impl FnMut([i32;3])->GenerationResult<OceanRuinTerrain>)->GenerationResult<OceanRuinAdjusted>{
        let t=assets.templates.get(&self.template)?;
        let mut transform=self.transform;
        let initial=height(StructureHeightmap::OceanFloorWg,transform.origin[0],transform.origin[2])?;
        require(initial>min_y&&i64::from(initial)-i64::from(min_y)<=4096,"ocean ruin floor bounds")?;
        transform.origin[1]=initial;
        let end=transform.block([add(t.size[0],-1)?,0,add(t.size[2],-1)?])?;
        let bounds=rectangle(transform.origin,end);
        let reference=initial-1;let bottom=add(min_y,1)?;let mut min=512;let mut deep=0;
        for z in bounds.0[1]..=bounds.1[1]{for x in bounds.0[0]..=bounds.1[0]{
            let mut y=reference;
            loop{let block=read([x,y,z])?;
                if !(block.air||block.fluid_water||block.ice_tag)||y<=bottom{break;}y-=1;
            }
            min=min.min(y);if y<reference-2{deep+=1;}
        }}
        let span=(i64::from(transform.origin[0])-i64::from(end[0])).abs();
        if reference-min>2&&i64::from(deep)>span-2{transform.origin[1]=add(min,1)?;}
        let piece=make_template_piece(assets,&self.template,transform,TemplateIgnoreMode::StructureAndAir,TemplateLiquidMode::ApplyNativeWaterlogging)?;
        Ok(OceanRuinAdjusted{piece,temperature:self.temperature,large:self.large,integrity:self.integrity})
    }
}


#[derive(Debug,Clone)]
pub struct OceanRuinChestIntent{pub loot:LootAssignment}
impl OceanRuinChestIntent{
    /// Native marker chest state samples actual FluidTags.WATER at the
    /// destination; orientation remains vanilla default (no reorient).
    pub fn state(&self,assets:&WorldgenAssets,fluid_water:bool)->GenerationResult<u32>{
        state_with(&assets.transforms,"minecraft:chest",&[("waterlogged",if fluid_water{"true"}else{"false"})])
    }
}
#[derive(Debug,Clone)]
pub struct DrownedSpawnIntent{pub block_position:[i32;3],pub persistent:bool,pub marker_replacement_after_native_spawn:u32}
#[derive(Debug)]
pub struct OceanRuinChunkPlan{
    pub blocks:Vec<ProjectedTemplateBlock>,pub chests:Vec<OceanRuinChestIntent>,pub drowned:Vec<DrownedSpawnIntent>,
    pub whole_piece_suspicious_count:usize,
}
/// StructureTemplate.loadPalette sorts full, other, BE groups by y,x,z.
/// The exact pinned 48 ocean ruin palettes use only the following full
/// blocks, stairs, air and DATA markers. Other assets must not reuse this
/// restricted sort classification as if their shapes were known.
fn ocean_order_group(name:&str,has_nbt:bool)->GenerationResult<u8>{
    if has_nbt{return Ok(2);}
    if matches!(name,"minecraft:air"|"minecraft:stone_brick_stairs"|"minecraft:sandstone_stairs"){return Ok(1);}
    require(matches!(name,"minecraft:gravel"|"minecraft:magma_block"|"minecraft:sand"|"minecraft:chiseled_stone_bricks"
        |"minecraft:polished_granite"|"minecraft:sea_lantern"|"minecraft:stone_bricks"|"minecraft:purple_glazed_terracotta"
        |"minecraft:cracked_stone_bricks"|"minecraft:mossy_stone_bricks"|"minecraft:cut_sandstone"|
        "minecraft:mossy_cobblestone"|"minecraft:dark_oak_planks"|"minecraft:prismarine"|"minecraft:spruce_planks"
        |"minecraft:chiseled_sandstone"|"minecraft:bricks"|"minecraft:sandstone"|"minecraft:cobblestone"
        |"minecraft:obsidian"|"minecraft:light_blue_terracotta"|"minecraft:polished_diorite"),"unknown ocean ruin palette geometry")?;
    Ok(0)
}
/// Actual ocean ruin processor order: BlockRot -> ignore structure and air
/// -> globally capped archaeology RuleProcessor (5 matches). Evaluate ALL
/// surviving blocks of the piece before clipping, so a neighbouring chunk
/// cannot independently mint five more suspicious blocks. DATA markers
/// are read separately from original template, exactly as postProcess.
pub fn plan_ocean_ruin_piece_chunk(assets:&WorldgenAssets,world_seed:i64,adjusted:&OceanRuinAdjusted,clip:ChunkClip,
    sea_level:i32)->GenerationResult<OceanRuinChunkPlan>{
    let piece=&adjusted.piece;
    require(piece.template.starts_with("minecraft:underwater_ruin/")&&piece.palette==0
        &&piece.ignore==TemplateIgnoreMode::StructureAndAir&&piece.liquid==TemplateLiquidMode::ApplyNativeWaterlogging
        &&[0.5,0.7,0.8,0.9].contains(&adjusted.integrity),"ocean ruin processor settings")?;
    let template=assets.templates.get(&piece.template)?;
    require(template.palettes.len()==1&&template.entities.is_empty()&&template.blocks.len()<=32768,"ocean ruin template bound")?;
    let palette=&template.palettes[0];let mut order=Vec::with_capacity(template.blocks.len());let mut unique=BTreeSet::new();
    for block in &template.blocks{
        let state=*palette.get(block.palette_index).ok_or_else(||invalid("ocean ruin palette index"))?;
        let name=state_name(&assets.transforms,state)?;
        let group=ocean_order_group(name,block.block_entity.is_some())?;
        let [x,y,z]=block.position;
        require(unique.insert(block.position),"duplicate ocean ruin template position")?;
        order.push(((group,y,x,z),block,state));
    }
    order.sort_by_key(|row|row.0);
    let mut full=Vec::<ProjectedTemplateBlock>::new();
    let mut markers=Vec::<([i32;3],String)>::new();
    for (_,block,source)in order{
        let pos=piece.transform.block(block.position)?;
        let name=state_name(&assets.transforms,source)?;
        if name=="minecraft:structure_block"{
            let nbt=block.block_entity.as_ref().ok_or_else(||invalid("ocean ruin marker NBT"))?;
            if nbt.get_str("mode")==Some("DATA")&&clip.contains(pos){
                markers.push((pos,nbt.get_str("metadata").ok_or_else(||invalid("ocean ruin DATA marker metadata"))?.to_owned()));
            }
            continue;
        }
        let mut rot=LegacyWorldgenRandom::from_seed(template_position_seed(pos));
        if rot.next_float()>adjusted.integrity||name=="minecraft:air"{continue;}
        let mirrored=assets.transforms.mirror(source,piece.transform.mirror).ok_or_else(||DimensionStructureError::BlockState(source.to_string()))?;
        let state=assets.transforms.rotate(mirrored,piece.transform.rotation).ok_or_else(||DimensionStructureError::BlockState(mirrored.to_string()))?;
        full.push(ProjectedTemplateBlock{position:pos,state,nbt:block.block_entity.clone()});
    }
    // CappedProcessor uses world-seeded SingleThreadedRandomSource,
    // forkPositional().at(template origin), then shuffles all indices.
    let mut root=LegacyWorldgenRandom::from_seed(world_seed);
    let mut shuffle=LegacyWorldgenRandom::from_seed(root.next_long()^template_position_seed(piece.transform.origin));
    let mut indices:Vec<usize>=(0..full.len()).collect();
    for n in (2..=indices.len()).rev(){let i=shuffle.next_int(n as u32)?as usize;indices.swap(n-1,i);}
    let (source,target,loot)=match adjusted.temperature{
        OceanRuinTemperature::Warm=>("minecraft:sand","minecraft:suspicious_sand","minecraft:archaeology/ocean_ruin_warm"),
        OceanRuinTemperature::Cold=>("minecraft:gravel","minecraft:suspicious_gravel","minecraft:archaeology/ocean_ruin_cold"),
    };
    let target=default_state(&assets.transforms,target)?;
    let mut changed=0;
    for index in indices{
        let b=&mut full[index];
        if state_name(&assets.transforms,b.state)?!=source{continue;}
        // BlockMatch/AlwaysTrue/PosAlwaysTrue consume no random values.
        // RuleProcessor re-seeds from current block position; AppendLoot
        // copies prior tag and appends LootTable + even zero LootTableSeed.
        use arrow_protocol::nbt::NbtTag;
        let mut nbt=b.nbt.take().unwrap_or_default();
        let seed=LegacyWorldgenRandom::from_seed(template_position_seed(b.position)).next_long();
        nbt.insert("LootTable",NbtTag::String(loot.to_owned()));nbt.insert("LootTableSeed",NbtTag::Long(seed));
        b.state=target;b.nbt=Some(nbt);changed+=1;
        if changed==5{break;}
    }
    let mut result=OceanRuinChunkPlan{blocks:full.into_iter().filter(|b|clip.contains(b.position)).collect(),
        chests:Vec::new(),drowned:Vec::new(),whole_piece_suspicious_count:changed};
    for(position,marker)in markers{
        if marker=="chest"{
            let loot_table=if adjusted.large{"minecraft:chests/underwater_ruin_big"}else{"minecraft:chests/underwater_ruin_small"};
            result.chests.push(OceanRuinChestIntent{loot:LootAssignment{position,loot_table}});
        }else if marker=="drowned"{
            let marker_replacement_after_native_spawn=default_state(&assets.transforms,if position[1]>sea_level{"minecraft:air"}else{"minecraft:water"})?;
            result.drowned.push(DrownedSpawnIntent{block_position:position,persistent:true,marker_replacement_after_native_spawn});
        }else{return Err(invalid("unknown ocean ruin DATA marker"));}
    }
    Ok(result)
}


/// ScatteredFeaturePiece / StructurePiece horizontal orientation uses a
/// different coordinate mapping from StructureTemplate rotation. Preserve
/// exact mirror/rotation state transforms, not a generic yaw approximation.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
enum PieceDirection{North,East,South,West}
impl PieceDirection{
    fn random(rng:&mut LegacyWorldgenRandom)->GenerationResult<Self>{
        Ok([Self::North,Self::East,Self::South,Self::West][rng.next_int(4)?as usize])
    }
    fn state_ops(self)->(BlockMirror,BlockRotation){
        match self{
            Self::North=>(BlockMirror::None,BlockRotation::None),
            Self::South=>(BlockMirror::LeftRight,BlockRotation::None),
            Self::East=>(BlockMirror::None,BlockRotation::Clockwise90),
            Self::West=>(BlockMirror::LeftRight,BlockRotation::Clockwise90),
        }
    }
    fn spans(self,width:i32,depth:i32)->(i32,i32){
        match self{Self::North|Self::South=>(width,depth),Self::East|Self::West=>(depth,width)}
    }
    fn world(self,origin:[i32;3],width:i32,depth:i32,p:[i32;3])->GenerationResult<[i32;3]>{
        let (span_x,span_z)=self.spans(width,depth);
        let(x,z)=match self{
            Self::North=>(p[0],span_z-1-p[2]),Self::South=>(p[0],p[2]),
            Self::East=>(p[2],p[0]),Self::West=>(span_x-1-p[2],p[0]),
        };
        shifted(origin,[x,p[1],z])
    }
    fn state(self,transforms:&BlockStateTransforms,state:u32)->GenerationResult<u32>{
        let(mirror,rotation)=self.state_ops();
        let v=transforms.mirror(state,mirror).ok_or_else(||DimensionStructureError::BlockState(state.to_string()))?;
        transforms.rotate(v,rotation).ok_or_else(||DimensionStructureError::BlockState(v.to_string()))
    }
}
#[derive(Debug,Clone,Copy)]
pub struct SwampHutStart{anchor_x:i32,anchor_z:i32,direction:PieceDirection}
#[derive(Debug,Clone,Copy)]
pub struct StructureSupportBlock{pub state:u32,pub liquid:bool}
#[derive(Debug,Clone,Copy)]
pub struct HutEntityIntent{
    pub entity:&'static str,pub position:[f64;3],pub persistent:bool,
    /// Native piece must mark Witch/Cat attempted before creation; this
    /// is not a success receipt or a repeat spawn on a later chunk pass.
    pub once_flag:&'static str,
    /// Official cats_spawn_as_black contains minecraft:swamp_hut.
    pub black_cat_structure_tag:bool,
}
#[derive(Debug,Clone,Copy)]
pub struct SwampHutProgress{
    pub previous_ground:Option<i32>,pub witch_attempted:bool,pub cat_attempted:bool,
}
#[derive(Debug)]
pub struct SwampHutPlan{
    pub ground_y:i32,pub block_writes:Vec<BlockPlacement>,
    pub shape_postprocess:BTreeSet<[i32;3]>,pub entities:Vec<HutEntityIntent>,
}
impl SwampHutStart{
    pub fn selected_start(assets:&WorldgenAssets,seed:i64,cx:i32,cz:i32)->GenerationResult<Self>{
        structure_definition(assets,"minecraft:swamp_hut","minecraft:swamp_hut")?;
        let mut rng=LegacyWorldgenRandom::for_structure(seed,cx,cz);
        Ok(Self{anchor_x:chunk_min(cx)?,anchor_z:chunk_min(cz)?,direction:PieceDirection::random(&mut rng)?})
    }
    /// Direct SwampHutPiece.postProcess block geometry from the official
    /// bytecode: 11 filled boxes, 10 fixture/opening blocks, 4 actual stair
    /// roof strips, 4 outer-corner stairs, plus four downward support posts.
    pub fn plan(&self,assets:&WorldgenAssets,clip:ChunkClip,progress:SwampHutProgress,
        mut height:impl FnMut(StructureHeightmap,i32,i32)->GenerationResult<i32>,
        mut support:impl FnMut([i32;3])->GenerationResult<StructureSupportBlock>)->GenerationResult<Option<SwampHutPlan>>{
        let SwampHutProgress{previous_ground,witch_attempted,cat_attempted}=progress;
        let(span_x,span_z)=self.direction.spans(7,9);
        let min_x=self.anchor_x;let min_z=self.anchor_z;
        let max_x=add(min_x,span_x-1)?;let max_z=add(min_z,span_z-1)?;
        let ground=if let Some(value)=previous_ground{require(value>=0,"invalid persisted hut ground")?;value}else{
            let mut sum=0i64;let mut count=0i64;
            for z in min_z..=max_z{for x in min_x..=max_x{
                if clip.contains([x,64,z]){sum+=i64::from(height(StructureHeightmap::MotionBlockingNoLeaves,x,z)?);count+=1;}
            }}
            if count==0{return Ok(None);}
            i32::try_from(sum/count).map_err(|_|DimensionStructureError::Overflow)?
        };
        require(ground>=clip.min_y&&ground<clip.max_y_exclusive&&i64::from(clip.max_y_exclusive)-i64::from(clip.min_y)<=4096,"hut ground bound")?;
        let origin=[self.anchor_x,ground,self.anchor_z];
        let mut out=SwampHutPlan{ground_y:ground,block_writes:Vec::new(),shape_postprocess:BTreeSet::new(),entities:Vec::new()};
        let plank=default_state(&assets.transforms,"minecraft:spruce_planks")?;
        let log=default_state(&assets.transforms,"minecraft:oak_log")?;
        let fence=default_state(&assets.transforms,"minecraft:oak_fence")?;
        let air=default_state(&assets.transforms,"minecraft:air")?;
        let pot=default_state(&assets.transforms,"minecraft:potted_red_mushroom")?;
        let table=default_state(&assets.transforms,"minecraft:crafting_table")?;
        let cauldron=default_state(&assets.transforms,"minecraft:cauldron")?;
        let stairs=|facing:&str,shape:&str|state_with(&assets.transforms,"minecraft:spruce_stairs",&[("facing",facing),("shape",shape)]);
        let mut place=|point:[i32;3],state:u32|->GenerationResult<()>{
            let p=self.direction.world(origin,7,9,point)?;
            if clip.contains(p){
                let state=self.direction.state(&assets.transforms,state)?;
                out.block_writes.push(BlockPlacement{position:p,state,operation:BlockPlanOperation::Set});
                if state_name(&assets.transforms,state)?=="minecraft:oak_fence"{out.shape_postprocess.insert(p);}
            }Ok(())
        };
        let mut fill=|a:[i32;3],b:[i32;3],state:u32|->GenerationResult<()>{
            for y in a[1]..=b[1]{for x in a[0]..=b[0]{for z in a[2]..=b[2]{place([x,y,z],state)?;}}}Ok(())
        };
        for(a,b,state)in [
            ([1,1,1],[5,1,7],plank),([1,4,2],[5,4,7],plank),([2,1,0],[4,1,0],plank),
            ([2,2,2],[3,3,2],plank),([1,2,3],[1,3,6],plank),([5,2,3],[5,3,6],plank),
            ([2,2,7],[4,3,7],plank),([1,0,2],[1,3,2],log),([5,0,2],[5,3,2],log),
            ([1,0,7],[1,3,7],log),([5,0,7],[5,3,7],log),
        ]{fill(a,b,state)?;}
        // Release the temporary closure before inserting the ordered fixtures.
        for(p,state)in [
            ([2,3,2],fence),([3,3,7],fence),([1,3,4],air),([5,3,4],air),([5,3,5],air),
            ([1,3,5],pot),([3,2,6],table),([4,2,6],cauldron),([1,2,1],fence),([5,2,1],fence),
        ]{place(p,state)?;}
        let north=stairs("north","straight")?;let east=stairs("east","straight")?;
        let west=stairs("west","straight")?;let south=stairs("south","straight")?;
        for(a,b,state)in [
            ([0,4,1],[6,4,1],north),([0,4,2],[0,4,7],east),
            ([6,4,2],[6,4,7],west),([0,4,8],[6,4,8],south),
        ]{for y in a[1]..=b[1]{for x in a[0]..=b[0]{for z in a[2]..=b[2]{place([x,y,z],state)?;}}}}
        for(p,facing,shape)in [
            ([0,4,1],"north","outer_right"),([6,4,1],"north","outer_left"),
            ([0,4,8],"south","outer_left"),([6,4,8],"south","outer_right"),
        ]{place(p,stairs(facing,shape)?)?;}
        // Native fillColumnDown uses original log default state without
        // directional transformation, stops at minY + 1 or first solid.
        for z in [2,7]{for x in [1,5]{
            let mut p=self.direction.world(origin,7,9,[x,-1,z])?;
            if !clip.contains(p){continue;}
            loop{
                let b=support(p)?;let name=state_name(&assets.transforms,b.state)?;
                let replaceable=b.liquid||matches!(name,"minecraft:air"|"minecraft:cave_air"|"minecraft:void_air"
                    |"minecraft:glow_lichen"|"minecraft:seagrass"|"minecraft:tall_seagrass");
                if !replaceable||p[1]<=clip.min_y+1{break;}
                out.block_writes.push(BlockPlacement{position:p,state:log,operation:BlockPlanOperation::Set});
                p[1]-=1;
            }
        }}
        let anchor=self.direction.world(origin,7,9,[2,2,5])?;
        if clip.contains(anchor){
            let position=[f64::from(anchor[0])+0.5,f64::from(anchor[1]),f64::from(anchor[2])+0.5];
            if !witch_attempted{out.entities.push(HutEntityIntent{entity:"minecraft:witch",position,persistent:true,once_flag:"Witch",black_cat_structure_tag:false});}
            if !cat_attempted{out.entities.push(HutEntityIntent{entity:"minecraft:cat",position,persistent:true,once_flag:"Cat",black_cat_structure_tag:true});}
        }
        Ok(Some(out))
    }
}


#[derive(Debug,Clone,Copy)]
struct PieceBounds{min:[i32;3],max:[i32;3]}
impl PieceBounds{
    fn from_corners(a:[i32;3],b:[i32;3])->Self{Self{
        min:std::array::from_fn(|i|a[i].min(b[i])),max:std::array::from_fn(|i|a[i].max(b[i])),
    }}
    fn intersects(self,other:Self)->bool{(0..3).all(|i|self.min[i]<=other.max[i]&&other.min[i]<=self.max[i])}
}
#[derive(Debug,Clone)]
pub struct EndCityPiecePlan{pub piece:TemplatePiecePlan,pub generation_depth:i32,bounds:PieceBounds}
#[derive(Debug)]
pub struct EndCityStart{pub pieces:Vec<EndCityPiecePlan>,pub tower_attached:bool,pub rejected_branches:usize}
#[derive(Clone,Copy)]
enum CitySection{House,Tower,Bridge,FatTower}
struct EndCityBuilder<'a>{assets:&'a WorldgenAssets,rng:LegacyWorldgenRandom,ship_created:bool,rejected_branches:usize}
fn rotate_by(a:BlockRotation,b:BlockRotation)->BlockRotation{
    [BlockRotation::None,BlockRotation::Clockwise90,BlockRotation::Clockwise180,BlockRotation::Counterclockwise90]
        [(a as usize+b as usize)%4]
}
impl EndCityBuilder<'_>{
    const TOWER_BRIDGES:[(BlockRotation,[i32;3]);4]=[
        (BlockRotation::None,[1,-1,0]),(BlockRotation::Clockwise90,[6,-1,1]),
        (BlockRotation::Counterclockwise90,[0,-1,5]),(BlockRotation::Clockwise180,[5,-1,6])];
    const FAT_BRIDGES:[(BlockRotation,[i32;3]);4]=[
        (BlockRotation::None,[4,-1,0]),(BlockRotation::Clockwise90,[12,-1,4]),
        (BlockRotation::Counterclockwise90,[0,-1,8]),(BlockRotation::Clockwise180,[8,-1,12])];
    fn coin(&mut self)->bool{self.rng.next_bits(1)!=0}
    fn root_piece(&self,out:&mut Vec<EndCityPiecePlan>,origin:[i32;3],name:&str,rotation:BlockRotation,
        overwrite:bool)->GenerationResult<EndCityPiecePlan>{
        require(out.len()<262_144,"End city piece admission limit")?;
        let transform=TemplateTransform{origin,pivot:[0,0,0],mirror:BlockMirror::None,rotation};
        let id=format!("minecraft:end_city/{name}");
        let t=self.assets.templates.get(&id)?;
        require(t.palettes.len()==1&&t.size.iter().all(|&v|v>0&&v<=64),"End city template size")?;
        let end=transform.block([t.size[0]-1,t.size[1]-1,t.size[2]-1])?;
        let piece=EndCityPiecePlan{piece:make_template_piece(self.assets,&id,transform,
            if overwrite{TemplateIgnoreMode::StructureBlock}else{TemplateIgnoreMode::StructureAndAir},
            TemplateLiquidMode::ApplyNativeWaterlogging)?,generation_depth:0,bounds:PieceBounds::from_corners(origin,end)};
        out.push(piece.clone());Ok(piece)
    }
    fn add(&self,out:&mut Vec<EndCityPiecePlan>,parent:&EndCityPiecePlan,offset:[i32;3],name:&str,
        rotation:BlockRotation,overwrite:bool)->GenerationResult<EndCityPiecePlan>{
        // calculateConnectedPosition(parent settings, offset, child settings,
        // ZERO): child pivot and mirror are zero/none, so parent rotation of
        // offset defines child origin.
        self.root_piece(out,parent.piece.transform.block(offset)?,name,rotation,overwrite)
    }
    fn recursive(&mut self,out:&mut Vec<EndCityPiecePlan>,section:CitySection,depth:i32,parent:&EndCityPiecePlan,
        offset:Option<[i32;3]>)->GenerationResult<bool>{
        if depth>8{self.rejected_branches+=1;return Ok(false);}
        let mut children=Vec::new();
        let generated=self.section(&mut children,section,depth,parent,offset)?;
        if !generated{self.rejected_branches+=1;return Ok(false);}
        let generation_depth=self.rng.next_bits(32)as i32;
        // Native uses FIRST intersecting old piece in ordered list, with
        // parent generation-depth matching. Do not replace this with a
        // merged-AABB or an arbitrary overlap-epsilon rule.
        for child in &mut children{
            child.generation_depth=generation_depth;
            if let Some(old)=out.iter().find(|old|old.bounds.intersects(child.bounds))
                && old.generation_depth!=parent.generation_depth{
                self.rejected_branches+=1;return Ok(false);
            }
        }
        require(out.len().checked_add(children.len()).is_some_and(|n|n<=262_144),"End city branch size")?;
        out.extend(children);Ok(true)
    }
    fn bridge_children(&mut self,out:&mut Vec<EndCityPiecePlan>,parent:&EndCityPiecePlan,depth:i32,
        offsets:&[(BlockRotation,[i32;3]);4])->GenerationResult<()>{
        let rot=parent.piece.transform.rotation;
        for &(turn,p)in offsets{
            if self.coin(){
                let child=self.add(out,parent,p,"bridge_end",rotate_by(rot,turn),true)?;
                // A rejected optional bridge leaves its initial bridge_end
                // piece; recursive() records the actual rejected branch.
                if !self.recursive(out,CitySection::Bridge,depth+1,&child,None)?{continue;}
            }
        }
        Ok(())
    }
    fn section(&mut self,out:&mut Vec<EndCityPiecePlan>,section:CitySection,depth:i32,parent:&EndCityPiecePlan,
        offset:Option<[i32;3]>)->GenerationResult<bool>{
        let rot=parent.piece.transform.rotation;
        match section{
            CitySection::House=>{
                let p=offset.ok_or_else(||invalid("missing house tower connection offset"))?;
                let mut current=self.add(out,parent,p,"base_floor",rot,true)?;
                let floors=self.rng.next_int(3)?;
                if floors==0{
                    self.add(out,&current,[-1,4,-1],"base_roof",rot,true)?;
                    return Ok(true);
                }
                current=self.add(out,&current,[-1,0,-1],"second_floor_2",rot,false)?;
                if floors==1{current=self.add(out,&current,[-1,8,-1],"second_roof",rot,false)?;}
                else{
                    current=self.add(out,&current,[-1,4,-1],"third_floor_2",rot,false)?;
                    current=self.add(out,&current,[-1,8,-1],"third_roof",rot,true)?;
                }
                if !self.recursive(out,CitySection::Tower,depth+1,&current,None)?{return Ok(true);}
                Ok(true)
            }
            CitySection::Tower=>{
                let p=[3+self.rng.next_int(2)?as i32,-3,3+self.rng.next_int(2)?as i32];
                let mut top=self.add(out,parent,p,"tower_base",rot,true)?;
                top=self.add(out,&top,[0,7,0],"tower_piece",rot,true)?;
                let mut bridge_head=if self.rng.next_int(3)?==0{Some(top.clone())}else{None};
                let floors=1+self.rng.next_int(3)?;
                for i in 0..floors{
                    top=self.add(out,&top,[0,4,0],"tower_piece",rot,true)?;
                    if i<floors-1&&self.coin(){bridge_head=Some(top.clone());}
                }
                if let Some(head)=bridge_head{
                    self.bridge_children(out,&head,depth,&Self::TOWER_BRIDGES)?;
                    self.add(out,&top,[-1,4,-1],"tower_top",rot,true)?;
                }else if depth==7{
                    self.add(out,&top,[-1,4,-1],"tower_top",rot,true)?;
                }else{return self.recursive(out,CitySection::FatTower,depth+1,&top,None);}
                Ok(true)
            }
            CitySection::Bridge=>{
                let length=1+self.rng.next_int(4)?;
                let mut top=self.add(out,parent,[0,0,-4],"bridge_piece",rot,true)?;
                top.generation_depth = -1;
                if let Some(last)=out.last_mut(){last.generation_depth = -1;}
                let mut rise=0;
                for _ in 0..length{
                    if self.coin(){top=self.add(out,&top,[0,rise,-4],"bridge_piece",rot,true)?;rise=0;}
                    else{
                        if self.coin(){top=self.add(out,&top,[0,rise,-4],"bridge_steep_stairs",rot,true)?;}
                        else{top=self.add(out,&top,[0,rise,-8],"bridge_gentle_stairs",rot,true)?;}
                        rise=4;
                    }
                }
                // shipCreated is the generator's one global bit and is
                // retained even if a later collision rejects this branch.
                if !self.ship_created&&self.rng.next_int((10-depth)as u32)?==0{
                    let offset=[-8+self.rng.next_int(8)?as i32,rise,-70+self.rng.next_int(10)?as i32];
                    self.add(out,&top,offset,"ship",rot,true)?;self.ship_created=true;
                }else if !self.recursive(out,CitySection::House,depth+1,&top,Some([-3,rise+1,-11]))?{return Ok(false);}
                self.add(out,&top,[4,rise,0],"bridge_end",rotate_by(rot,BlockRotation::Clockwise180),true)?;
                if let Some(last)=out.last_mut(){last.generation_depth = -1;}
                Ok(true)
            }
            CitySection::FatTower=>{
                let mut top=self.add(out,parent,[-3,4,-3],"fat_tower_base",rot,true)?;
                top=self.add(out,&top,[0,4,0],"fat_tower_middle",rot,true)?;
                for _ in 0..2{
                    if self.rng.next_int(3)?==0{break;}
                    top=self.add(out,&top,[0,8,0],"fat_tower_middle",rot,true)?;
                    self.bridge_children(out,&top,depth,&Self::FAT_BRIDGES)?;
                }
                self.add(out,&top,[-2,8,-2],"fat_tower_top",rot,true)?;
                Ok(true)
            }
        }
    }
}
impl EndCityStart{
    /// Exact selected-start generation from EndCityStructure. Caller owns
    /// real structure-set/biome-tag eligibility and first OCCUPIED
    /// WORLD_SURFACE_WG terrain queries, not motion blocking estimates.
    pub fn selected_start(assets:&WorldgenAssets,seed:i64,cx:i32,cz:i32,column_can_be_valid:bool,
        mut first_occupied:impl FnMut(i32,i32)->GenerationResult<i32>,mut valid_biome:impl FnMut([i32;3])->GenerationResult<bool>)
        ->GenerationResult<Option<Self>>{
        structure_definition(assets,"minecraft:end_city","minecraft:end_city")?;
        if !column_can_be_valid{return Ok(None);}
        let mut builder=EndCityBuilder{assets,rng:LegacyWorldgenRandom::for_structure(seed,cx,cz),ship_created:false,rejected_branches:0};
        let rot=builder.rng.next_rotation()?;
        let(x,z)=(add(chunk_min(cx)?,7)?,add(chunk_min(cz)?,7)?);
        let(dx,dz)=match rot{
            BlockRotation::None=>(5,5),BlockRotation::Clockwise90=>(-5,5),
            BlockRotation::Clockwise180=>(-5,-5),BlockRotation::Counterclockwise90=>(5,-5),
        };
        let x2=add(x,dx)?;let z2=add(z,dz)?;
        let mut y=i32::MAX;
        for(a,b)in[(x,z),(x,z2),(x2,z),(x2,z2)]{y=y.min(first_occupied(a,b)?);}
        if y<60||!valid_biome([x,y,z])?{return Ok(None);}
        let mut pieces=Vec::new();
        let base=builder.root_piece(&mut pieces,[x,y,z],"base_floor",rot,true)?;
        let floor2=builder.add(&mut pieces,&base,[-1,0,-1],"second_floor_1",rot,false)?;
        let floor3=builder.add(&mut pieces,&floor2,[-1,4,-1],"third_floor_1",rot,false)?;
        let roof=builder.add(&mut pieces,&floor3,[-1,8,-1],"third_roof",rot,true)?;
        let tower_attached=builder.recursive(&mut pieces,CitySection::Tower,1,&roof,None)?;
        Ok(Some(Self{pieces,tower_attached,rejected_branches:builder.rejected_branches}))
    }
}
#[derive(Debug,Clone,Copy)]
pub enum EndCityEntityIntent{
    Shulker{position:[f64;3]},
    ElytraFrame{block_position:[i32;3],facing:&'static str},
}
#[derive(Debug)]
pub struct EndCityChunkProjection{
    pub blocks:Vec<ProjectedTemplateBlock>,pub loot:Vec<LootAssignment>,pub entities:Vec<EndCityEntityIntent>,
}
/// Actual EndCityPiece ignore processor and DATA marker handlers. Entity
/// spawnability and successful creation remain native; do not add an
/// entity when that owner validation/receipt is absent.
pub fn plan_end_city_piece_chunk(assets:&WorldgenAssets,plan:&EndCityPiecePlan,clip:ChunkClip,
    mut spawnable:impl FnMut([i32;3])->GenerationResult<bool>)->GenerationResult<EndCityChunkProjection>{
    require(plan.piece.template.starts_with("minecraft:end_city/"),"non-End-city template")?;
    let raw=project_template_chunk(assets,&plan.piece.template,plan.piece.palette,plan.piece.transform,clip)?;
    require(raw.entities.is_empty(),"pinned End city template contains raw entities")?;
    let mut out=EndCityChunkProjection{blocks:Vec::new(),loot:Vec::new(),entities:Vec::new()};
    for b in raw.blocks{
        let name=state_name(&assets.transforms,b.state)?;
        if name!="minecraft:structure_block"{
            if name=="minecraft:air"&&plan.piece.ignore==TemplateIgnoreMode::StructureAndAir{continue;}
            out.blocks.push(b);continue;
        }
        let nbt=b.nbt.as_ref().ok_or_else(||invalid("End city DATA marker NBT"))?;
        if nbt.get_str("mode")!=Some("DATA"){continue;}
        let m=nbt.get_str("metadata").ok_or_else(||invalid("End city marker metadata"))?;
        if m.starts_with("Chest"){
            let p=shifted(b.position,[0,-1,0])?;
            if clip.contains(p){out.loot.push(LootAssignment{position:p,loot_table:"minecraft:chests/end_city_treasure"});}
        }else if m.starts_with("Sentry"){
            if spawnable(b.position)?{
                let[x,y,z]=b.position;
                out.entities.push(EndCityEntityIntent::Shulker{position:[f64::from(x)+0.5,f64::from(y),f64::from(z)+0.5]});
            }
        }else if m.starts_with("Elytra"){
            if spawnable(b.position)?{
                let facing=match plan.piece.transform.rotation{
                    BlockRotation::None=>"south",BlockRotation::Clockwise90=>"west",
                    BlockRotation::Clockwise180=>"north",BlockRotation::Counterclockwise90=>"east",
                };
                out.entities.push(EndCityEntityIntent::ElytraFrame{block_position:b.position,facing});
            }
        }else{return Err(invalid("unknown End city DATA marker"));}
    }
    Ok(out)
}


// Selection/grounding of the seven actual RuinedPortalStructure definitions.
// This is the native generation stub and piece settings, NOT the postprocess
// output: age, protected-block, lava, blackstone and terrain spread must still
// run against their real world owner; raw template blocks are not their result.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum PortalVerticalPlacement{Underground,OnLandSurface,PartlyBuried,InMountain,OnOceanFloor,InNether}
impl PortalVerticalPlacement{
    pub fn heightmap(self)->StructureHeightmap{
        if self==Self::OnOceanFloor{StructureHeightmap::OceanFloorWg}else{StructureHeightmap::WorldSurfaceWg}
    }
}
#[derive(Debug,Clone,Copy)]
pub struct RuinedPortalProperties{
    pub cold:bool,pub mossiness:f32,pub air_pocket:bool,pub overgrown:bool,pub vines:bool,pub replace_with_blackstone:bool,
}
#[derive(Debug,Clone,Copy)]
struct PortalSetup{
    placement:PortalVerticalPlacement,air_probability:f32,can_be_cold:bool,mossiness:f32,
    overgrown:bool,vines:bool,replace_with_blackstone:bool,weight:f32,
}
impl PortalSetup{
    fn parse(v:&Value)->GenerationResult<Self>{
        let placement=match v.get("placement").and_then(Value::as_str){
            Some("underground")=>PortalVerticalPlacement::Underground,
            Some("on_land_surface")=>PortalVerticalPlacement::OnLandSurface,
            Some("partly_buried")=>PortalVerticalPlacement::PartlyBuried,
            Some("in_mountain")=>PortalVerticalPlacement::InMountain,
            Some("on_ocean_floor")=>PortalVerticalPlacement::OnOceanFloor,
            Some("in_nether")=>PortalVerticalPlacement::InNether,
            _=>return Err(invalid("unknown ruined portal vertical placement")),
        };
        let number=|k|v.get(k).and_then(Value::as_f64).map(|n|n as f32).filter(|n|n.is_finite())
            .ok_or_else(||invalid("ruined portal setup number"));
        let flag=|k|v.get(k).and_then(Value::as_bool).ok_or_else(||invalid("ruined portal setup boolean"));
        let air_probability=number("air_pocket_probability")?;let mossiness=number("mossiness")?;let weight=number("weight")?;
        require((0.0..=1.0).contains(&air_probability)&&(0.0..=1.0).contains(&mossiness)&&weight>0.0,"ruined portal setup bounds")?;
        Ok(Self{placement,air_probability,can_be_cold:flag("can_be_cold")?,mossiness,
            overgrown:flag("overgrown")?,vines:flag("vines")?,replace_with_blackstone:flag("replace_with_blackstone")?,weight})
    }
}
#[derive(Debug,Clone,Copy)]
pub struct RuinedPortalSelection{
    pub seed:i64,pub chunk:[i32;2],pub min_y:i32,pub max_y_exclusive:i32,
}
#[derive(Debug,Clone)]
pub struct RuinedPortalStart{
    pub piece:TemplatePiecePlan,pub placement:PortalVerticalPlacement,pub properties:RuinedPortalProperties,
}
impl RuinedPortalStart{
    /// Exact findGenerationPoint, with real owner getBaseHeight/getBaseColumn
    /// height-map opacity and selected structure biome validation. ColdEnoughToSnow
    /// takes the block position and sea level, and resolves the noise biome by quart.
    /// No permissive default opacity or biome is supplied.
    pub fn selected_start(assets:&WorldgenAssets,id:&str,selection:RuinedPortalSelection,
        base_height:impl FnMut(StructureHeightmap,i32,i32)->GenerationResult<i32>,
        base_opaque:impl FnMut(StructureHeightmap,[i32;3])->GenerationResult<bool>,
        valid_biome:impl FnMut([i32;3])->GenerationResult<bool>,
        mut cold_enough_to_snow:impl FnMut([i32;3])->GenerationResult<bool>)->GenerationResult<Option<Self>>{
        let Some((name,transform,setup,air))=select_portal_geometry(assets,id,selection,
            base_height,base_opaque,valid_biome)?else{return Ok(None);};
        let cold=setup.can_be_cold&&cold_enough_to_snow(transform.origin)?;
        let properties=RuinedPortalProperties{cold,mossiness:setup.mossiness,air_pocket:air,
            overgrown:setup.overgrown,vines:setup.vines,replace_with_blackstone:setup.replace_with_blackstone};
        let piece=make_template_piece(assets,&name,transform,if air{TemplateIgnoreMode::StructureBlock}
            else{TemplateIgnoreMode::StructureAndAir},TemplateLiquidMode::ApplyNativeWaterlogging)?;
        Ok(Some(Self{piece,placement:setup.placement,properties}))
    }
    /// The same selected portal geometry and generation-point gate as
    /// selected_start, before cold-specific piece postprocess properties.
    /// Locate does not need to fabricate a cold property or place anything.
    pub fn selected_generation_point(assets:&WorldgenAssets,id:&str,selection:RuinedPortalSelection,
        base_height:impl FnMut(StructureHeightmap,i32,i32)->GenerationResult<i32>,
        base_opaque:impl FnMut(StructureHeightmap,[i32;3])->GenerationResult<bool>,
        valid_biome:impl FnMut([i32;3])->GenerationResult<bool>)->GenerationResult<Option<[i32;3]>>{
        Ok(select_portal_geometry(assets,id,selection,base_height,base_opaque,valid_biome)?
            .map(|(_,transform,_,_)|transform.origin))
    }
}
fn select_portal_geometry(assets:&WorldgenAssets,id:&str,selection:RuinedPortalSelection,
    mut base_height:impl FnMut(StructureHeightmap,i32,i32)->GenerationResult<i32>,
    mut base_opaque:impl FnMut(StructureHeightmap,[i32;3])->GenerationResult<bool>,
    mut valid_biome:impl FnMut([i32;3])->GenerationResult<bool>)
    ->GenerationResult<Option<(String,TemplateTransform,PortalSetup,bool)>>{
        let RuinedPortalSelection{seed,chunk:[cx,cz],min_y,max_y_exclusive}=selection;
        let definition=structure_definition(assets,id,"minecraft:ruined_portal")?;
        require(matches!(id,"minecraft:ruined_portal"|"minecraft:ruined_portal_desert"|"minecraft:ruined_portal_jungle"
            |"minecraft:ruined_portal_mountain"|"minecraft:ruined_portal_nether"|"minecraft:ruined_portal_ocean"
            |"minecraft:ruined_portal_swamp"),"unknown pinned ruined portal structure")?;
        let physical_span=i64::from(max_y_exclusive)-i64::from(min_y);
        require((16..=4096).contains(&physical_span)&&(-4096..=4096).contains(&min_y)
            &&(-4096..=4096).contains(&max_y_exclusive),"invalid portal noise column limits")?;
        let raw=definition.parameters.get("setups").and_then(Value::as_array).ok_or_else(||invalid("missing ruined portal setups"))?;
        require(!raw.is_empty()&&raw.len()<=64,"ruined portal setup count")?;
        let setups=raw.iter().map(PortalSetup::parse).collect::<GenerationResult<Vec<_>>>()?;
        let mut rng=LegacyWorldgenRandom::for_structure(seed,cx,cz);
        let setup=if setups.len()==1{setups[0]}else{
            let total=setups.iter().fold(0.0f32,|sum,row|sum+row.weight);
            require(total.is_finite()&&total>0.0,"ruined portal weight total")?;
            let mut n=rng.next_float();let mut chosen=None;
            for row in setups{n-=row.weight/total;if n<0.0{chosen=Some(row);break;}}
            chosen.ok_or_else(||invalid("ruined portal setup draw exhausted"))?
        };
        let air=match setup.air_probability{0.0=>false,1.0=>true,p=>rng.next_float()<p};
        let name=if rng.next_float()<0.05{format!("minecraft:ruined_portal/giant_portal_{}",rng.next_int(3)?+1)}
            else{format!("minecraft:ruined_portal/portal_{}",rng.next_int(10)?+1)};
        let template=assets.templates.get(&name)?;
        require(template.size.iter().all(|&n|n>0&&n<=64),"ruined portal template size")?;
        let rotation=rng.next_rotation()?;
        let mirror=if rng.next_float()<0.5{BlockMirror::None}else{BlockMirror::FrontBack};
        let mut transform=TemplateTransform{origin:[chunk_min(cx)?,0,chunk_min(cz)?],
            pivot:[template.size[0]/2,0,template.size[2]/2],mirror,rotation};
        let bounds=PieceBounds::from_corners(transform.block([0,0,0])?,
            transform.block([template.size[0]-1,template.size[1]-1,template.size[2]-1])?);
        let center_x=add(bounds.min[0],(bounds.max[0]-bounds.min[0]+1)/2)?;
        let center_z=add(bounds.min[2],(bounds.max[2]-bounds.min[2]+1)/2)?;
        let map=setup.placement.heightmap();
        let height=base_height(map,center_x,center_z)?;
        require(height>=min_y&&height<=max_y_exclusive,"base height outside dimension")?;
        let surface=add(height,-1)?;let floor=add(min_y,15)?;
        let buried=add(surface,-template.size[1])?;
        let interval=|rng:&mut LegacyWorldgenRandom,lo,hi|if lo<hi{rng.next_between(lo,hi)}else{Ok(hi)};
        let mut y=match setup.placement{
            PortalVerticalPlacement::InNether=>if air{rng.next_between(32,100)?}
                else if rng.next_float()<0.5{rng.next_between(27,29)?}else{rng.next_between(29,100)?},
            PortalVerticalPlacement::InMountain=>interval(&mut rng,70,buried)?,
            PortalVerticalPlacement::Underground=>interval(&mut rng,floor,buried)?,
            PortalVerticalPlacement::PartlyBuried=>add(buried,rng.next_between(2,8)?)?,
            _=>surface,
        };
        // The Java algorithm asks four base NoiseColumns, then descends until
        // three corners satisfy the placement's heightmap opacity predicate.
        // Up to floor (exclusive); its exact below-floor result is retained.
        while y>floor{
            let mut opaque=0;
            for(x,z)in[(bounds.min[0],bounds.min[2]),(bounds.max[0],bounds.min[2]),
                       (bounds.min[0],bounds.max[2]),(bounds.max[0],bounds.max[2])]{
                if base_opaque(map,[x,y,z])?{opaque+=1;if opaque==3{break;}}
            }
            if opaque==3{break;}
            y=add(y,-1)?;
        }
        transform.origin[1]=y;
        if !valid_biome(transform.origin)?{return Ok(None);}
        Ok(Some((name,transform,setup,air)))
}


/// Exact pinned portal template processor output and native post-place
/// jigsaw replacement writes. These are pre-placement data, not a terrain
/// spreading result or successful native chest/block-entity placement.
#[derive(Debug)]
pub struct RuinedPortalTemplateProjection{
    pub template_blocks:Vec<ProjectedTemplateBlock>,
    pub after_successful_template_place:Vec<BlockPlacement>,
}
fn copy_state_properties(t:&BlockStateTransforms,state:u32,name:&str,only:Option<&[&str]>)->GenerationResult<u32>{
    let source=t.describe(state).ok_or_else(||DimensionStructureError::BlockState(state.to_string()))?;
    let mut target=t.describe(default_state(t,name)?).ok_or_else(||DimensionStructureError::BlockState(name.to_owned()))?.clone();
    for (k,v) in &source.properties{
        if only.is_some_and(|keys|!keys.contains(&k.as_str())){continue;}
        if let Some(value)=target.properties.get_mut(k){*value=v.clone();}
    }
    t.resolve_exact(&target).ok_or_else(||DimensionStructureError::BlockState(name.to_owned()))
}
pub(crate) fn portal_age(assets:&WorldgenAssets,state:u32,position:[i32;3],mossiness:f32)->GenerationResult<u32>{
    let t=&assets.transforms;
    let name=state_name(t,state)?;
    let tagged=|tag:&str|assets.block_tags.get(tag).map(|set|set.contains(name))
        .ok_or_else(||DimensionStructureError::MissingAsset(tag.to_owned()));
    let mut rng=LegacyWorldgenRandom::from_seed(template_position_seed(position));
    // BlockAgeProcessor uses its own fresh positional source. For full
    // stone it constructs BOTH random stair candidates before moss draw.
    let random_stair=|rng:&mut LegacyWorldgenRandom,name|{
        let facing=["north","east","south","west"][rng.next_int(4)?as usize];
        let half=["top","bottom"][rng.next_int(2)?as usize];
        state_with(t,name,&[("facing",facing),("half",half)])
    };
    let choose=|rng:&mut LegacyWorldgenRandom,dry:[u32;2],wet:[u32;2]|->GenerationResult<u32>{
        let row=if rng.next_float()<mossiness{wet}else{dry};Ok(row[rng.next_int(2)?as usize])
    };
    if matches!(name,"minecraft:stone_bricks"|"minecraft:stone"|"minecraft:chiseled_stone_bricks"){
        if rng.next_float()>=0.5{return Ok(state);}
        let dry=[default_state(t,"minecraft:cracked_stone_bricks")?,random_stair(&mut rng,"minecraft:stone_brick_stairs")?];
        let wet=[default_state(t,"minecraft:mossy_stone_bricks")?,random_stair(&mut rng,"minecraft:mossy_stone_brick_stairs")?];
        return choose(&mut rng,dry,wet);
    }
    // The integrated asset loader now provides the actual resolved tag registry.
    if tagged("minecraft:stairs")?{
        if rng.next_float()>=0.5{return Ok(state);}
        return choose(&mut rng,[default_state(t,"minecraft:stone_slab")?,default_state(t,"minecraft:stone_brick_slab")?],
            [copy_state_properties(t,state,"minecraft:mossy_stone_brick_stairs",None)?,default_state(t,"minecraft:mossy_stone_brick_slab")?]);
    }
    if tagged("minecraft:slabs")?{
        if rng.next_float()<mossiness{return copy_state_properties(t,state,"minecraft:mossy_stone_brick_slab",None);}
    }else if tagged("minecraft:walls")?{
        if rng.next_float()<mossiness{return copy_state_properties(t,state,"minecraft:mossy_stone_brick_wall",None);}
    }else if name=="minecraft:obsidian"&&rng.next_float()<0.15{return default_state(t,"minecraft:crying_obsidian");}
    Ok(state)
}
pub(crate) fn portal_blackstone(t:&BlockStateTransforms,state:u32)->GenerationResult<u32>{
    let to=match state_name(t,state)?{
        "minecraft:cobblestone"|"minecraft:mossy_cobblestone"=>"minecraft:blackstone",
        "minecraft:stone"=>"minecraft:polished_blackstone",
        "minecraft:stone_bricks"|"minecraft:mossy_stone_bricks"=>"minecraft:polished_blackstone_bricks",
        "minecraft:cobblestone_stairs"|"minecraft:mossy_cobblestone_stairs"=>"minecraft:blackstone_stairs",
        "minecraft:stone_stairs"=>"minecraft:polished_blackstone_stairs",
        "minecraft:stone_brick_stairs"|"minecraft:mossy_stone_brick_stairs"=>"minecraft:polished_blackstone_brick_stairs",
        "minecraft:cobblestone_slab"|"minecraft:mossy_cobblestone_slab"=>"minecraft:blackstone_slab",
        "minecraft:smooth_stone_slab"|"minecraft:stone_slab"=>"minecraft:polished_blackstone_slab",
        "minecraft:stone_brick_slab"|"minecraft:mossy_stone_brick_slab"=>"minecraft:polished_blackstone_brick_slab",
        "minecraft:stone_brick_wall"|"minecraft:mossy_stone_brick_wall"=>"minecraft:polished_blackstone_brick_wall",
        "minecraft:cobblestone_wall"|"minecraft:mossy_cobblestone_wall"=>"minecraft:blackstone_wall",
        "minecraft:chiseled_stone_bricks"=>"minecraft:chiseled_polished_blackstone",
        "minecraft:cracked_stone_bricks"=>"minecraft:cracked_polished_blackstone_bricks",
        "minecraft:iron_bars"=>"minecraft:iron_chain",
        _=>return Ok(state),
    };
    // Native BlackstoneReplaceProcessor copies ONLY facing, half, slab
    // type; don't preserve shape/waterlogging/wall props implicitly.
    copy_state_properties(t,state,to,Some(&["facing","half","type"]))
}
/// Actual LavaSubmergedBlockProcessor: only literal lava and non-full
/// OUTLINE shape, not collision/opaque flags. The real shape owner must
/// answer when required; never query it for non-lava preimages.
pub(crate) fn lava_submerged_state(assets:&WorldgenAssets,old:u32,state:u32,mut full_shape:impl FnMut()->GenerationResult<bool>)->GenerationResult<u32>{
    let t=&assets.transforms;
    if state_name(t,old)?=="minecraft:lava"&&!full_shape()?{default_state(t,"minecraft:lava")}else{Ok(state)}
}
/// RuinedPortalPiece.makeSettings processor chain; each invocation must
/// read actual pre-placement owner states and exact full-shape predicate.
/// Rotation of state is after all processors, not before positional aging.
/// Native terrain spreading/drips and vegetation still require ordered
/// WorldGenLevel writes and its live decoration random stream.
pub fn plan_ruined_portal_template_chunk(assets:&WorldgenAssets,plan:&RuinedPortalStart,clip:ChunkClip,
    mut terrain:impl FnMut([i32;3])->GenerationResult<u32>,
    mut full_shape:impl FnMut([i32;3],u32)->GenerationResult<bool>)->GenerationResult<RuinedPortalTemplateProjection>{
    let piece=&plan.piece;let t=&assets.transforms;
    require(piece.template.starts_with("minecraft:ruined_portal/"),"non-portal template")?;
    require(plan.properties.mossiness.is_finite()&&(0.0..=1.0).contains(&plan.properties.mossiness),"portal mossiness")?;
    let template=assets.templates.get(&piece.template)?;
    require(template.entities.is_empty()&&template.size.iter().all(|&n|n>0&&n<=64)&&template.blocks.len()<=262_144,
        "pinned ruined portal template shape")?;
    let palette=template.palettes.get(piece.palette).ok_or_else(||invalid("portal palette index"))?;
    for &id in palette{
        let name=state_name(t,id)?;
        require(matches!(name,"minecraft:air"|"minecraft:chest"|"minecraft:chiseled_stone_bricks"|"minecraft:cracked_stone_bricks"
            |"minecraft:gold_block"|"minecraft:iron_bars"|"minecraft:lava"|"minecraft:netherrack"|"minecraft:obsidian"
            |"minecraft:stone"|"minecraft:stone_brick_slab"|"minecraft:stone_brick_stairs"|"minecraft:stone_brick_wall"
            |"minecraft:stone_bricks"|"minecraft:mossy_stone_bricks"|"minecraft:stone_slab"|"minecraft:smooth_stone_slab"
            |"minecraft:jigsaw"|"minecraft:magma_block"|"minecraft:structure_block"),"unexpected pinned portal palette block")?;
    }
    let mut result=RuinedPortalTemplateProjection{template_blocks:Vec::new(),after_successful_template_place:Vec::new()};
    let mut seen=BTreeSet::new();
    for b in &template.blocks{
        let pos=piece.transform.block(b.position)?;
        if !clip.contains(pos){continue;}
        require(seen.insert(pos),"duplicate portal template position")?;
        let mut state=*palette.get(b.palette_index).ok_or_else(||invalid("portal block palette index"))?;
        let name=state_name(t,state)?;
        if name=="minecraft:structure_block"{continue;}
        // TemplateStructurePiece.postProcess re-scans original JIGSAW
        // blocks after successful template placement; the pinned five
        // markers' final_state values are literally air or netherrack.
        if name=="minecraft:jigsaw"{
            let value=b.block_entity.as_ref().and_then(|v|v.get_str("final_state")).ok_or_else(||invalid("portal jigsaw final_state"))?;
            require(matches!(value,"minecraft:air"|"minecraft:netherrack"),"unknown pinned portal jigsaw state")?;
            result.after_successful_template_place.push(BlockPlacement{position:pos,state:default_state(t,value)?,operation:BlockPlanOperation::Set});
        }
        if name=="minecraft:air"&&!plan.properties.air_pocket{continue;}
        let mut rules=LegacyWorldgenRandom::from_seed(template_position_seed(pos));
        let replacement=match name{
            "minecraft:gold_block" if rules.next_float()<0.3=>Some("minecraft:air"),
            "minecraft:lava" if plan.placement==PortalVerticalPlacement::OnOceanFloor=>Some("minecraft:magma_block"),
            "minecraft:lava" if plan.properties.cold=>Some("minecraft:netherrack"),
            "minecraft:lava" if rules.next_float()<0.2=>Some("minecraft:magma_block"),
            "minecraft:netherrack" if !plan.properties.cold&&rules.next_float()<0.07=>Some("minecraft:magma_block"),
            _=>None,
        };
        if let Some(name)=replacement{state=default_state(t,name)?;}
        state=portal_age(assets,state,pos,plan.properties.mossiness)?;
        let old=terrain(pos)?;let old_name=state_name(t,old)?;
        let protected=assets.block_tags.get("minecraft:features_cannot_replace")
            .ok_or_else(||DimensionStructureError::MissingAsset("minecraft:features_cannot_replace".to_owned()))?;
        if protected.contains(old_name){continue;}
        state=lava_submerged_state(assets,old,state,||full_shape(pos,state))?;
        if plan.properties.replace_with_blackstone{state=portal_blackstone(t,state)?;}
        let mirrored=t.mirror(state,piece.transform.mirror).ok_or_else(||DimensionStructureError::BlockState(state.to_string()))?;
        let state=t.rotate(mirrored,piece.transform.rotation).ok_or_else(||DimensionStructureError::BlockState(mirrored.to_string()))?;
        result.template_blocks.push(ProjectedTemplateBlock{position:pos,state,nbt:b.block_entity.clone()});
    }
    Ok(result)
}


// Dimension-specific terrain orchestration. These calls evaluate the
// integrated WG-3A-3 shared density and material objects. No Overworld
// adapter or duplicated density/noise implementation.
#[derive(Debug)]
struct DimensionTerrain<'a>{
    assets:&'a WorldgenAssets,settings:&'a NoiseSettings,kind:DimensionKind,
    graph:CompiledDensityGraph,material:DimensionMaterialProgram,zoom_seed:i64,air:u32,
}
/// BiomeManager uses SHA256.hashLong(...).asLong(), the first eight bytes
/// in little endian, and getFiddledDistance over its eight quart corners.
/// The existing worldgen.rs helpers are private; this local implementation
/// is confined to the official BiomeManager operation.
fn dimension_biome_seed(seed:i64)->i64{
    use sha2::{Digest,Sha256};
    let digest=Sha256::digest(seed.to_le_bytes());
    i64::from_le_bytes(std::array::from_fn(|i|digest[i]))
}
fn dimension_biome_corner(seed:i64,pos:[i32;3])->[i32;3]{
    fn lcg(s:i64,n:i64)->i64{
        s.wrapping_mul(s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407)).wrapping_add(n)
    }
    fn fiddle(s:i64)->f64{((s>>24).rem_euclid(1024)as f64/1024.0-0.5)*0.9}
    let p=pos.map(|n|n.wrapping_sub(2));
    let base=p.map(|n|n>>2);let f=p.map(|n|f64::from(n&3)/4.0);
    let mut result=base;let mut best=f64::INFINITY;
    for i in 0..8{
        let bits=[(i>>2)&1,(i>>1)&1,i&1];
        let q=std::array::from_fn(|k|base[k]+bits[k]);let mut jitter=seed;
        for _ in 0..2{for c in q{jitter=lcg(jitter,i64::from(c));}}
        let x=f[0]-f64::from(bits[0])+fiddle(jitter);
        jitter=lcg(jitter,seed);let y=f[1]-f64::from(bits[1])+fiddle(jitter);
        jitter=lcg(jitter,seed);let z=f[2]-f64::from(bits[2])+fiddle(jitter);
        let distance=z*z+y*y+x*x;
        if distance<best{best=distance;result=q;}
    }
    result
}
fn dimension_chunk_origin(cx:i32,cz:i32)->GenerationResult<[i32;2]>{
    let x=chunk_min(cx)?;let z=chunk_min(cz)?;
    require((-30_000_000..=29_999_984).contains(&x)&&(-30_000_000..=29_999_984).contains(&z),
        "dimension chunk outside vanilla horizontal bound")?;
    Ok([x,z])
}
impl<'a> DimensionTerrain<'a>{
    fn new(assets:&'a WorldgenAssets,seed:i64,kind:DimensionKind)->GenerationResult<Self>{
        let (id,settings)=match kind{DimensionKind::Nether=>("minecraft:nether",nether_settings(assets)?),
            DimensionKind::End=>("minecraft:end",end_settings(assets)?)};
        let graph=CompiledDensityGraph::compile_dimension(assets,id,seed)?;
        require(!graph.has_aquifers()&&settings.aquifers.is_none(),"unexpected dimension aquifer graph")?;
        let material=DimensionMaterialProgram::for_dimension(assets,id,seed)?;
        for name in kind.biome_ids(){require(assets.biomes.contains_key(*name),"missing dimension biome")?;}
        let air=default_state(&assets.transforms,"minecraft:air")?;
        Ok(Self{assets,settings,kind,graph,material,zoom_seed:dimension_biome_seed(seed),air})
    }
    fn quart_biome(&self,d:&mut DensityCursor<'_>,nether:&mut NetherBiomeSampler,quart:[i32;3])->GenerationResult<&'static str>{
        let [qx,qy,qz]=quart;
        let [x,y,z]=[qx.checked_mul(4).ok_or(DimensionStructureError::Overflow)?,
            qy.checked_mul(4).ok_or(DimensionStructureError::Overflow)?,
            qz.checked_mul(4).ok_or(DimensionStructureError::Overflow)?];
        match self.kind{
            DimensionKind::Nether=>nether.find(d.router("temperature",x,y,z)?,d.router("vegetation",x,y,z)?),
            DimensionKind::End=>{
                let cx=qx.div_euclid(4);let cz=qz.div_euclid(4);
                if i64::from(cx)*i64::from(cx)+i64::from(cz)*i64::from(cz)<=4096{return Ok("minecraft:the_end");}
                // TheEndBiomeSource samples the same compiled EndIsland
                // erosion router at the chunk center, not a radial guess.
                let erosion=d.router("erosion",add(chunk_min(cx)?,8)?,y,add(chunk_min(cz)?,8)?)?;
                require(erosion.is_finite(),"nonfinite End climate erosion")?;
                Ok(if erosion>0.25{"minecraft:end_highlands"}else if erosion>= -0.0625{"minecraft:end_midlands"}
                    else if erosion< -0.21875{"minecraft:small_end_islands"}else{"minecraft:end_barrens"})
            }
        }
    }
    fn fill_biomes(&self,d:&mut DensityCursor<'_>,cx:i32,cz:i32)->GenerationResult<Vec<Vec<&'static str>>>{
        // ChunkAccess/LevelChunkSection.fillBiomesFromNoise: section
        // bottom up, X then quart Y then Z. Entire physical height.
        let qx=cx.checked_mul(4).ok_or(DimensionStructureError::Overflow)?;
        let qz=cz.checked_mul(4).ok_or(DimensionStructureError::Overflow)?;
        let mut result=Vec::with_capacity(16);
        let mut nether=NetherBiomeSampler::default();
        for sy in 0..16{
            let mut data=vec![None;64];
            for x in 0..4usize{for y in 0..4usize{for z in 0..4usize{
                let biome=self.quart_biome(d,&mut nether,[add(qx,x as i32)?,sy*4+y as i32,add(qz,z as i32)?])?;
                data[crate::types::section_biome_index(x,y,z)]=Some(biome);
            }}}
            result.push(data.into_iter().collect::<Option<Vec<_>>>().ok_or_else(||invalid("incomplete quart biome data"))?);
        }
        Ok(result)
    }
    fn surface_biome(&self,d:&mut DensityCursor<'_>,cache:&mut BTreeMap<[i32;2],Vec<Vec<&'static str>>>,pos:[i32;3])
        ->GenerationResult<&'static str>{
        let [x,y,z]=dimension_biome_corner(self.zoom_seed,pos);let y=y.clamp(0,63);
        let c=[x.div_euclid(4),z.div_euclid(4)];
        if let std::collections::btree_map::Entry::Vacant(e)=cache.entry(c){e.insert(self.fill_biomes(d,c[0],c[1])?);}
        let section=(y/4)as usize;
        let index=crate::types::section_biome_index(x.rem_euclid(4)as usize,(y%4)as usize,z.rem_euclid(4)as usize);
        cache.get(&c).and_then(|sections|sections.get(section)).and_then(|s|s.get(index)).copied()
            .ok_or_else(||invalid("missing exact material biome"))
    }
    fn base_state(&self,d:&mut DensityCursor<'_>,x:i32,y:i32,z:i32)->GenerationResult<u32>{
        if !(self.settings.min_y..self.settings.min_y+self.settings.height).contains(&y){return Ok(self.air);}
        let density=d.router("final_density",x,y,z)?;
        require(density.is_finite(),"nonfinite final dimension density")?;
        // Aquifer.createDisabled: positive density -> default stone, else
        // global fluid picker. In the dimension 0..128 generation range,
        // the lava-below--54 special branch is unreachable.
        Ok(if density>0.0{self.settings.default_block}else if y<self.settings.sea_level{self.settings.default_fluid}else{self.air})
    }
    fn generate_terrain(&self,cx:i32,cz:i32,beardifier:Option<&crate::worldgen_p1::BeardifierDensity>)
        ->GenerationResult<DimensionChunk>{
        let [bx,bz]=dimension_chunk_origin(cx,cz)?;let mut d=self.graph.cursor_with_beardifier(beardifier);
        let mut biomes=BTreeMap::<[i32;2],Vec<Vec<&'static str>>>::new();
        biomes.insert([cx,cz],self.fill_biomes(&mut d,cx,cz)?);
        // Pinned dimension_type physical range is 0..256, noise settings
        // range is 0..128. Explicit air above the noise extent is physical
        // generation semantics; the 64 quart Y levels still have biomes.
        let mut sections=vec![vec![self.air;4096];16];
        let index=|x:usize,y:usize,z:usize|(y/16,crate::types::section_block_index(x,y%16,z));
        let mut top=[[0i32;16];16];
        for (x,row) in top.iter_mut().enumerate(){for (z,cell) in row.iter_mut().enumerate(){
            for y in 0..self.settings.height as usize{
                let state=self.base_state(&mut d,bx+x as i32,y as i32,bz+z as i32)?;
                let (section,i)=index(x,y,z);sections[section][i]=state;
                if state!=self.air{*cell=y as i32+1;}
            }
        }}
        for x in 0..16usize{for z in 0..16usize{
            let gx=bx+x as i32;let gz=bz+z as i32;
            let surface_depth=self.material.surface_depth(gx,gz)?;
            let secondary=self.material.surface_secondary(gx,gz)?;
            let min_surface=self.material.min_surface_level(&mut d,gx,gz,surface_depth)?;
            let dx=top[(x+1).min(15)][z]-top[x.saturating_sub(1)][z];
            let dz=top[x][(z+1).min(15)]-top[x][z.saturating_sub(1)];
            let mut above=0;let mut water=i32::MIN;
            let mut bottom=i32::MAX;
            // Native MaterialSystem scans downward from first free height.
            // Solid-depth below stops at actual air/fluid, including the
            // minY-1 boundary. Writes above do not change untouched below.
            for y in (0..=top[x][z]).rev(){
                let (section,i)=index(x,y as usize,z);let state=sections[section][i];
                if state==self.air{above=0;water=i32::MIN;continue;}
                if crate::block_props::block_meta(state).has_fluid(){if water==i32::MIN{water=y+1;}continue;}
                if bottom>=y{
                    bottom=0;
                    for q in (0..y).rev(){
                        let (s,i)=index(x,q as usize,z);let state=sections[s][i];
                        if state==self.air||crate::block_props::block_meta(state).has_fluid(){bottom=q+1;break;}
                    }
                }
                above+=1;
                let biome=self.surface_biome(&mut d,&mut biomes,[gx,y,gz])?;
                let point=DimensionMaterialPoint{pos:[gx,y,gz],above,below:y-bottom+1,water_height:water,
                    surface_depth,secondary,min_surface,gradient_x:dx,gradient_z:dz,biome};
                if let Some(state)=self.material.sample_column_point(self.assets,&mut d,&point)?{sections[section][i]=state;}
            }
        }}
        let biomes=biomes.remove(&[cx,cz]).ok_or_else(||invalid("missing generated dimension biome section"))?
            .into_iter().map(|row|row.into_iter().map(str::to_owned).collect()).collect();
        DimensionChunk::from_postimage(self.assets,self.kind,cx,cz,sections,biomes)
    }
}
#[derive(Debug)]
pub struct NetherGenerator<'a>{terrain:DimensionTerrain<'a>}
impl<'a> NetherGenerator<'a>{
    pub fn new(assets:&'a WorldgenAssets,seed:i64)->GenerationResult<Self>{
        Ok(Self{terrain:DimensionTerrain::new(assets,seed,DimensionKind::Nether)?})
    }
    pub fn compiled_density_graph(&self)->&CompiledDensityGraph{&self.terrain.graph}
    pub fn sample_biome(&self,quart_x:i32,quart_y:i32,quart_z:i32)->GenerationResult<&'static str>{
        self.terrain.quart_biome(&mut self.terrain.graph.cursor(),&mut NetherBiomeSampler::default(),[quart_x,quart_y,quart_z])
    }
    pub fn base_column(&self,x:i32,z:i32)->GenerationResult<Vec<u32>>{
        let mut d=self.terrain.graph.cursor();
        (0..256).map(|y|self.terrain.base_state(&mut d,x,y,z)).collect()
    }
    pub fn generate_chunk(&self,cx:i32,cz:i32)->GenerationResult<DimensionChunk>{
        self.terrain.generate_terrain(cx,cz,None)
    }
    /// Actual structure beardifier stage when an authoritative start set
    /// supplies density contributions. Carvers and feature steps are separate.
    pub fn generate_chunk_with_structures(&self,cx:i32,cz:i32,beardifier:&crate::worldgen_p1::BeardifierDensity)
        ->GenerationResult<DimensionChunk>{self.terrain.generate_terrain(cx,cz,Some(beardifier))}
}
#[derive(Debug)]
pub struct EndGenerator<'a>{terrain:DimensionTerrain<'a>,seed:i64}
impl<'a> EndGenerator<'a>{
    pub fn new(assets:&'a WorldgenAssets,seed:i64)->GenerationResult<Self>{
        Ok(Self{terrain:DimensionTerrain::new(assets,seed,DimensionKind::End)?,seed})
    }
    pub fn compiled_density_graph(&self)->&CompiledDensityGraph{&self.terrain.graph}
    pub fn sample_biome(&self,quart_x:i32,quart_y:i32,quart_z:i32)->GenerationResult<&'static str>{
        self.terrain.quart_biome(&mut self.terrain.graph.cursor(),&mut NetherBiomeSampler::default(),[quart_x,quart_y,quart_z])
    }
    pub fn base_column(&self,x:i32,z:i32)->GenerationResult<Vec<u32>>{
        let mut d=self.terrain.graph.cursor();
        (0..256).map(|y|self.terrain.base_state(&mut d,x,y,z)).collect()
    }
    pub fn generate_terrain_chunk(&self,cx:i32,cz:i32,beardifier:Option<&crate::worldgen_p1::BeardifierDensity>)
        ->GenerationResult<DimensionChunk>{self.terrain.generate_terrain(cx,cz,beardifier)}
    /// Terrain + the official End spike placed feature's deterministic static
    /// clipped postimage. Crystal entities and their conditional pedestal/fire
    /// writes remain native, with intents on the returned chunk.
    pub fn generate_chunk(&self,cx:i32,cz:i32)->GenerationResult<DimensionChunk>{
        self.generate_chunk_with_features(cx,cz,None)
    }
    pub fn generate_chunk_with_features(&self,cx:i32,cz:i32,beardifier:Option<&crate::worldgen_p1::BeardifierDensity>)
        ->GenerationResult<DimensionChunk>{
        let assets=self.terrain.assets;
        let mut chunk=self.terrain.generate_terrain(cx,cz,beardifier)?;
        let placed=assets.registries.get("placed_feature").and_then(|rows|rows.get("minecraft:end_spike"))
            .ok_or_else(||DimensionStructureError::MissingAsset("minecraft:end_spike placed feature".to_owned()))?;
        require(placed.get("feature").and_then(Value::as_str)==Some("minecraft:end_spike")&&
            placed.get("placement").and_then(Value::as_array).is_some_and(|v|v.len()==1&&v[0].get("type").and_then(Value::as_str)==Some("minecraft:biome")),
            "End spike placed feature differs from pinned data")?;
        // Every seeded spike center and its neighbouring footprint lie
        // well inside the official THE_END central biome. Clipping yields
        // the same local static footprint without cross-chunk writes.
        let plan=plan_spike_chunk(assets,self.seed,ChunkClip::new(cx,cz,0,256)?)?;
        if !plan.blocks.is_empty(){
            require(self.sample_biome(cx.checked_mul(4).ok_or(DimensionStructureError::Overflow)?,0,
                cz.checked_mul(4).ok_or(DimensionStructureError::Overflow)?)?=="minecraft:the_end","End spike biome eligibility")?;
            chunk.apply_static_block_plan(assets,&plan.blocks)?;
        }
        chunk.end_crystals=plan.crystals;
        Ok(chunk)
    }
    /// The exit portal isn't part of the_End biome's placed-feature list.
    /// EnderDragonFight.spawnExitPortal owns active/inactive state, saved
    /// position, actual heightmap, and drop effects; project only after that
    /// owner selects the real location and portal state.
    pub fn project_fight_podium(&self,cx:i32,cz:i32,podium:EndFightPodium)->GenerationResult<Vec<BlockPlacement>>{
        plan_end_podium_at(self.terrain.assets,podium.position,podium.active,ChunkClip::new(cx,cz,0,256)?)
    }
}
#[derive(Debug,Clone,Copy)]
pub struct EndFightPodium{pub position:[i32;3],pub active:bool}
impl EndFightPodium{
    /// Dragon fight's actual height selection when no saved exitPortalLocation
    /// exists: first free MOTION_BLOCKING_NO_LEAVES height minus one, descend
    /// existing bedrock while y>63 and clamp to physical minY+1.
    pub fn select(assets:&WorldgenAssets,saved:Option<[i32;3]>,origin_x:i32,origin_z:i32,active:bool,
        mut motion_height:impl FnMut(i32,i32)->GenerationResult<i32>,
        mut terrain:impl FnMut([i32;3])->GenerationResult<u32>)->GenerationResult<Self>{
        end_settings(assets)?;
        let position=if let Some(p)=saved{p}else{
            let height=motion_height(origin_x,origin_z)?;
            require((0..=256).contains(&height),"End dragon-fight heightmap outside dimension")?;
            let bedrock=default_state(&assets.transforms,"minecraft:bedrock")?;
            let mut y=height-1;
            while y>63&&terrain([origin_x,y,origin_z])?==bedrock{y-=1;}
            [origin_x,y.max(1),origin_z]
        };
        require((1..253).contains(&position[1]),"saved End exit podium outside physical placement range")?;
        Ok(Self{position,active})
    }
}


// JungleTempleStructure/SinglePieceStructure and JungleTemplePiece geometry.
// All bounds and operation order below are derived from the pinned 26.3
// postProcess calls, including the six loop ranges and four native loot
// placements. MossStoneSelector draws before clipping individual writes.
#[derive(Debug,Clone,Copy)]
pub struct JungleTempleStart{anchor:[i32;2],direction:PieceDirection}
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum JungleLootFlag{Trap1,Trap2,MainChest,HiddenChest}
impl JungleLootFlag{fn index(self)->usize{match self{Self::Trap1=>0,Self::Trap2=>1,Self::MainChest=>2,Self::HiddenChest=>3}}}
#[derive(Debug,Clone,Copy)]
pub struct JungleTempleProgress{pub ground_y:Option<i32>,pub placed:[bool;4]}
impl JungleTempleProgress{pub const fn new()->Self{Self{ground_y:None,placed:[false;4]}}}
impl Default for JungleTempleProgress{fn default()->Self{Self::new()}}
#[derive(Debug,Clone,Copy)]
pub struct JungleLootIntent{
    pub flag:JungleLootFlag,pub position:[i32;3],pub loot_table:&'static str,
    /// Dispensers have a pre-rotated state; chest state needs native
    /// neighbor-dependent StructurePiece.reorient against earlier writes.
    pub dispenser_state:Option<u32>,
}
#[derive(Debug,Clone,Copy)]
pub struct JungleLootReceipt{pub flag:JungleLootFlag,pub position:[i32;3],pub placed:bool}
#[derive(Debug)]
pub enum JungleTempleStep{Blocks(Vec<BlockPlacement>),NativeLoot(JungleLootIntent),Finished(JungleTempleProgress)}
#[derive(Debug,Clone,Copy)]
enum JungleOp{Moss([i32;3],[i32;3]),Set([i32;3],[i32;3],u32),Loot(JungleLootFlag,[i32;3],Option<u32>)}
#[derive(Debug)]
pub struct JungleTempleChunk{
    start:JungleTempleStart,clip:ChunkClip,progress:JungleTempleProgress,
    ops:Vec<JungleOp>,cursor:usize,pending:Option<JungleLootIntent>,finished:bool,poisoned:bool,
}
impl JungleTempleStart{
    /// Actual SinglePieceStructure.getLowestY tests unrotated width/depth
    /// corner first-occupied WORLD_SURFACE_WG heights against sea level.
    /// couldValidBiomeExistOnTopOfChunkCenter is supplied by real owner.
    pub fn selected_start(assets:&WorldgenAssets,seed:i64,cx:i32,cz:i32,sea_level:i32,column_can_be_valid:bool,
        mut first_occupied:impl FnMut(i32,i32)->GenerationResult<i32>)->GenerationResult<Option<Self>>{
        structure_definition(assets,"minecraft:jungle_pyramid","minecraft:jungle_temple")?;
        if !column_can_be_valid{return Ok(None);}
        let[x,z]=dimension_chunk_origin(cx,cz)?;
        let x2=add(x,12)?;let z2=add(z,15)?;
        let mut lowest=i32::MAX;
        for(a,b)in[(x,z),(x,z2),(x2,z),(x2,z2)]{lowest=lowest.min(first_occupied(a,b)?);}
        if lowest<sea_level{return Ok(None);}
        let mut rng=LegacyWorldgenRandom::for_structure(seed,cx,cz);
        Ok(Some(Self{anchor:[x,z],direction:PieceDirection::random(&mut rng)?}))
    }
    /// ScatteredFeaturePiece.updateAverageGroundHeight uses the actual
    /// first processed clip intersecting the piece at Y64 and persists HPos.
    pub fn begin_chunk(&self,assets:&WorldgenAssets,clip:ChunkClip,mut progress:JungleTempleProgress,
        mut height:impl FnMut(StructureHeightmap,i32,i32)->GenerationResult<i32>)->GenerationResult<Option<JungleTempleChunk>>{
        let (width,depth)=self.direction.spans(12,15);
        let [x,z]=self.anchor;let x2=add(x,width-1)?;let z2=add(z,depth-1)?;
        let ground=if let Some(h)=progress.ground_y{require(h>=0,"invalid persisted jungle ground")?;h}else{
            let mut sum=0i64;let mut count=0i64;
            for z in z..=z2{for x in x..=x2{
                if clip.contains([x,64,z]){sum+=i64::from(height(StructureHeightmap::MotionBlockingNoLeaves,x,z)?);count+=1;}
            }}
            if count==0{return Ok(None);}
            i32::try_from(sum/count).map_err(|_|DimensionStructureError::Overflow)?
        };
        require(ground>=clip.min_y&&ground<clip.max_y_exclusive,"jungle ground outside dimension")?;
        progress.ground_y=Some(ground);
        Ok(Some(JungleTempleChunk{start:*self,clip,progress,ops:jungle_geometry(assets)?,cursor:0,pending:None,finished:false,poisoned:false}))
    }
}
fn jungle_geometry(assets:&WorldgenAssets)->GenerationResult<Vec<JungleOp>>{
    let t=&assets.transforms;let air=default_state(t,"minecraft:air")?;
    let free=default_state(t,"minecraft:mossy_cobblestone")?;
    let brick=default_state(t,"minecraft:chiseled_stone_bricks")?;
    let stairs=|dir|state_with(t,"minecraft:cobblestone_stairs",&[("facing",dir)]);
    let north=stairs("north")?;let east=stairs("east")?;let south=stairs("south")?;let west=stairs("west")?;
    let hook=|dir|state_with(t,"minecraft:tripwire_hook",&[("facing",dir),("attached","true")]);
    let wire=|a,b|state_with(t,"minecraft:tripwire",&[(a,"true"),(b,"true"),("attached","true")]);
    let red=|a:&str,b:&str|state_with(t,"minecraft:redstone_wire",&[(a,"side"),(b,"side")]);
    let vine=|dir|state_with(t,"minecraft:vine",&[(dir,"true")]);
    let dispenser=|dir|state_with(t,"minecraft:dispenser",&[("facing",dir)]);
    let mut ops=Vec::new();
    macro_rules! m{($a:expr,$b:expr)=>{ops.push(JungleOp::Moss($a,$b))};}
    macro_rules! b{($a:expr,$b:expr,$s:expr)=>{ops.push(JungleOp::Set($a,$b,$s))};}
    macro_rules! p{($p:expr,$s:expr)=>{b!($p,$p,$s)};}
    macro_rules! a{($a:expr,$b:expr)=>{b!($a,$b,air)};}
    m!([0,-4,0],[11,0,14]);
    for(lo,hi)in[([2,1,2],[9,2,2]),([2,1,12],[9,2,12]),([2,1,3],[2,2,11]),([9,1,3],[9,2,11]),
        ([1,3,1],[10,6,1]),([1,3,13],[10,6,13]),([1,3,2],[1,6,12]),([10,3,2],[10,6,12]),
        ([2,3,2],[9,3,12]),([2,6,2],[9,6,12]),([3,7,3],[8,7,11]),([4,8,4],[7,8,10])]{m!(lo,hi);}
    for(lo,hi)in[([3,1,3],[8,2,11]),([4,3,6],[7,3,9]),([2,4,2],[9,5,12]),([4,6,5],[7,6,9]),
        ([5,7,6],[6,7,8]),([5,1,2],[6,2,2]),([5,2,12],[6,2,12]),([5,5,1],[6,5,1]),([5,5,13],[6,5,13])]{a!(lo,hi);}
    for pos in [[1,5,5],[10,5,5],[1,5,9],[10,5,9]]{p!(pos,air);}
    for z in [0,14]{for x in [2,4,7,9]{m!([x,4,z],[x,5,z]);}}
    m!([5,6,0],[6,6,0]);
    for x in [0,11]{
        for z in (2..=12).step_by(2){m!([x,4,z],[x,5,z]);}
        m!([x,6,5],[x,6,5]);m!([x,6,9],[x,6,9]);
    }
    for(lo,hi)in[([2,7,2],[2,9,2]),([9,7,2],[9,9,2]),([2,7,12],[2,9,12]),([9,7,12],[9,9,12]),
        ([4,9,4],[4,9,4]),([7,9,4],[7,9,4]),([4,9,10],[4,9,10]),([7,9,10],[7,9,10]),([5,9,7],[6,9,7])]{m!(lo,hi);}
    for(pos,state)in[([5,9,6],north),([6,9,6],north),([5,9,8],south),([6,9,8],south),
        ([4,0,0],north),([5,0,0],north),([6,0,0],north),([7,0,0],north),
        ([4,1,8],north),([4,2,9],north),([4,3,10],north),([7,1,8],north),([7,2,9],north),([7,3,10],north)]{p!(pos,state);}
    m!([4,1,9],[4,1,9]);m!([7,1,9],[7,1,9]);m!([4,1,10],[7,2,10]);m!([5,4,5],[6,4,5]);
    p!([4,4,5],east);p!([7,4,5],west);
    for i in 0..4{p!([5,-i,6+i],south);p!([6,-i,6+i],south);a!([5,-i,7+i],[6,-i,9+i]);}
    a!([1,-3,12],[10,-1,13]);a!([1,-3,1],[3,-1,13]);a!([1,-3,1],[9,-1,5]);
    for z in (1..=13).step_by(2){m!([1,-3,z],[1,-2,z]);}
    for z in (2..=12).step_by(2){m!([1,-1,z],[3,-1,z]);}
    m!([2,-2,1],[5,-2,1]);m!([7,-2,1],[9,-2,1]);m!([6,-3,1],[6,-3,1]);m!([6,-1,1],[6,-1,1]);
    p!([1,-3,8],hook("east")?);p!([4,-3,8],hook("west")?);
    p!([2,-3,8],wire("east","west")?);p!([3,-3,8],wire("east","west")?);
    let ns=red("north","south")?;let ew=red("east","west")?;
    for z in [7,6,5,4,3,2]{p!([5,-3,z],ns);}
    p!([5,-3,1],red("north","west")?);p!([4,-3,1],ew);p!([3,-3,1],free);
    ops.push(JungleOp::Loot(JungleLootFlag::Trap1,[3,-2,1],Some(dispenser("north")?)));
    p!([3,-2,2],vine("south")?);
    p!([7,-3,1],hook("north")?);p!([7,-3,5],hook("south")?);
    let ns_trip=wire("north","south")?;for z in [2,3,4]{p!([7,-3,z],ns_trip);}
    p!([8,-3,6],ew);p!([9,-3,6],red("west","south")?);
    p!([9,-3,5],state_with(t,"minecraft:redstone_wire",&[("north","side"),("south","up")])?);
    p!([9,-3,4],free);p!([9,-2,4],ns);
    ops.push(JungleOp::Loot(JungleLootFlag::Trap2,[9,-2,3],Some(dispenser("west")?)));
    p!([8,-1,3],vine("east")?);p!([8,-2,3],vine("east")?);
    ops.push(JungleOp::Loot(JungleLootFlag::MainChest,[8,-3,3],None));
    for p in [[9,-3,2],[8,-3,1],[4,-3,5],[5,-2,5],[5,-1,5],[6,-3,5],[7,-2,5],[7,-1,5],[8,-3,5]]{p!(p,free);}
    m!([9,-1,1],[9,-1,5]);a!([8,-3,8],[10,-1,10]);
    for x in [8,9,10]{p!([x,-2,11],brick);}
    let lever=state_with(t,"minecraft:lever",&[("facing","north"),("face","wall")])?;
    for x in [8,9,10]{p!([x,-2,12],lever);}
    m!([8,-3,8],[8,-3,10]);m!([10,-3,8],[10,-3,10]);p!([10,-2,9],free);
    p!([8,-2,9],ns);p!([8,-2,10],ns);
    p!([10,-1,9],state_with(t,"minecraft:redstone_wire",&[("north","side"),("south","side"),("east","side"),("west","side")])?);
    p!([9,-2,8],state_with(t,"minecraft:sticky_piston",&[("facing","up")])?);
    let piston=state_with(t,"minecraft:sticky_piston",&[("facing","west")])?;
    p!([10,-2,8],piston);p!([10,-1,8],piston);
    p!([10,-2,10],state_with(t,"minecraft:repeater",&[("facing","north")])?);
    ops.push(JungleOp::Loot(JungleLootFlag::HiddenChest,[9,-3,10],None));
    Ok(ops)
}
impl JungleTempleChunk{
    /// The caller must apply each Blocks batch in order using native
    /// StructurePiece.placeBlock semantics (including fluid/postprocessing).
    /// When NativeLoot is emitted, call the native chest/dispenser owner
    /// before advancing: the live decoration random stream conditionally
    /// consumes nextLong only when a correct native BE was actually created.
    pub fn next_step(&mut self,assets:&WorldgenAssets,next_float:impl FnMut()->GenerationResult<f32>)->GenerationResult<JungleTempleStep>{
        require(!self.poisoned,"jungle placement aborted; native RNG/owner must reconcile")?;
        let result=self.next_step_inner(assets,next_float);
        if result.is_err(){self.poisoned=true;}
        result
    }
    fn next_step_inner(&mut self,assets:&WorldgenAssets,mut next_float:impl FnMut()->GenerationResult<f32>)->GenerationResult<JungleTempleStep>{
        require(self.pending.is_none()&&!self.finished,"jungle placement awaiting native receipt or already finished")?;
        let origin=[self.start.anchor[0],self.progress.ground_y.ok_or_else(||invalid("jungle ground absent"))?,self.start.anchor[1]];
        let t=&assets.transforms;let cobble=default_state(t,"minecraft:cobblestone")?;
        let moss=default_state(t,"minecraft:mossy_cobblestone")?;
        let mut writes=Vec::new();
        while let Some(op)=self.ops.get(self.cursor).copied(){
            let (lo,hi,state)=match op{
                JungleOp::Moss(lo,hi)=>(lo,hi,None),
                JungleOp::Set(lo,hi,state)=>(lo,hi,Some(self.start.direction.state(t,state)?)),
                JungleOp::Loot(flag,local,dispenser)=>{
                    let p=self.start.direction.world(origin,12,15,local)?;
                    if self.progress.placed[flag.index()]||!self.clip.contains(p){self.cursor+=1;continue;}
                    if !writes.is_empty(){return Ok(JungleTempleStep::Blocks(writes));}
                    let loot=JungleLootIntent{flag,position:p,loot_table:if dispenser.is_some(){"minecraft:chests/jungle_temple_dispenser"}
                        else{"minecraft:chests/jungle_temple"},dispenser_state:dispenser.map(|state|self.start.direction.state(t,state)).transpose()?};
                    self.pending=Some(loot);self.cursor+=1;return Ok(JungleTempleStep::NativeLoot(loot));
                }
            };
            for y in lo[1]..=hi[1]{for x in lo[0]..=hi[0]{for z in lo[2]..=hi[2]{
                let state=if let Some(id)=state{id}else{
                    let f=next_float()?;require(f.is_finite()&&(0.0..1.0).contains(&f),"invalid native decoration RNG float")?;
                    if f<0.4{cobble}else{moss}
                };
                let p=self.start.direction.world(origin,12,15,[x,y,z])?;
                if self.clip.contains(p){writes.push(BlockPlacement{position:p,state,operation:BlockPlanOperation::Set});}
            }}}
            self.cursor+=1;
        }
        if !writes.is_empty(){return Ok(JungleTempleStep::Blocks(writes));}
        self.finished=true;Ok(JungleTempleStep::Finished(self.progress))
    }
    /// Only a corresponding native createChest/createDispenser result can
    /// change the Java piece's persisted placed flag. No receipt synthesized.
    pub fn complete_loot(&mut self,receipt:JungleLootReceipt)->GenerationResult<()>{
        require(!self.poisoned,"jungle placement aborted; native owner must reconcile")?;
        let pending=self.pending.ok_or_else(||invalid("no pending jungle loot action"))?;
        require(receipt.flag==pending.flag&&receipt.position==pending.position,"jungle loot receipt mismatch")?;
        self.progress.placed[receipt.flag.index()]=receipt.placed;self.pending=None;Ok(())
    }
}

// Exact DesertPyramidPiece static geometry extraction. The bounded Java
// constant-coordinate loops were expanded from javap; the 441 original
// fillColumnDown calls remain one explicit 21x21 ordered support loop.
// The 56 main boxes/178 individual writes, 14 cellar stairs writes,
// 12 cellar boxes/19 writes and archaeology markers retain their ordering.
#[derive(Debug,Clone,Copy)]
enum DesertMainOp{Box([i32;3],[i32;3],u32,u32),Set([i32;3],u32),SupportGrid(u32)}
#[derive(Debug,Clone,Copy)]
enum DesertCellarOp{
    Box([i32;3],[i32;3],u32,u32,bool),Set([i32;3],u32),
    Candidate([i32;3],[i32;3]),Roof([i32;3],[i32;3]),
}

fn desert_main_geometry(assets:&WorldgenAssets)->GenerationResult<Vec<DesertMainOp>>{
    let t=&assets.transforms;
    let air=default_state(t,"minecraft:air")?;
    let blue_terracotta=default_state(t,"minecraft:blue_terracotta")?;
    let chiseled_sandstone=default_state(t,"minecraft:chiseled_sandstone")?;
    let cut_sandstone=default_state(t,"minecraft:cut_sandstone")?;
    let orange_terracotta=default_state(t,"minecraft:orange_terracotta")?;
    let sandstone=default_state(t,"minecraft:sandstone")?;
    let sandstone_slab=default_state(t,"minecraft:sandstone_slab")?;
    let sandstone_stairs_east=state_with(t,"minecraft:sandstone_stairs",&[("facing","east")])?;
    let sandstone_stairs_north=state_with(t,"minecraft:sandstone_stairs",&[("facing","north")])?;
    let sandstone_stairs_south=state_with(t,"minecraft:sandstone_stairs",&[("facing","south")])?;
    let sandstone_stairs_west=state_with(t,"minecraft:sandstone_stairs",&[("facing","west")])?;
    let stone_pressure_plate=default_state(t,"minecraft:stone_pressure_plate")?;
    let tnt=default_state(t,"minecraft:tnt")?;
    Ok(vec![
        DesertMainOp::Box([0,-4,0],[20,0,20],sandstone,sandstone),
        DesertMainOp::Box([1,1,1],[19,1,19],sandstone,sandstone),
        DesertMainOp::Box([2,1,2],[18,1,18],air,air),
        DesertMainOp::Box([2,2,2],[18,2,18],sandstone,sandstone),
        DesertMainOp::Box([3,2,3],[17,2,17],air,air),
        DesertMainOp::Box([3,3,3],[17,3,17],sandstone,sandstone),
        DesertMainOp::Box([4,3,4],[16,3,16],air,air),
        DesertMainOp::Box([4,4,4],[16,4,16],sandstone,sandstone),
        DesertMainOp::Box([5,4,5],[15,4,15],air,air),
        DesertMainOp::Box([5,5,5],[15,5,15],sandstone,sandstone),
        DesertMainOp::Box([6,5,6],[14,5,14],air,air),
        DesertMainOp::Box([6,6,6],[14,6,14],sandstone,sandstone),
        DesertMainOp::Box([7,6,7],[13,6,13],air,air),
        DesertMainOp::Box([7,7,7],[13,7,13],sandstone,sandstone),
        DesertMainOp::Box([8,7,8],[12,7,12],air,air),
        DesertMainOp::Box([8,8,8],[12,8,12],sandstone,sandstone),
        DesertMainOp::Box([9,8,9],[11,8,11],air,air),
        DesertMainOp::Box([9,9,9],[11,9,11],sandstone,sandstone),
        DesertMainOp::Box([10,9,10],[10,9,10],air,air),
        DesertMainOp::SupportGrid(sandstone),
        DesertMainOp::Box([0,0,0],[4,9,4],sandstone,air),
        DesertMainOp::Box([1,10,1],[3,10,3],sandstone,sandstone),
        DesertMainOp::Set([2,10,0],sandstone_stairs_north),
        DesertMainOp::Set([2,10,4],sandstone_stairs_south),
        DesertMainOp::Set([0,10,2],sandstone_stairs_east),
        DesertMainOp::Set([4,10,2],sandstone_stairs_west),
        DesertMainOp::Box([16,0,0],[20,9,4],sandstone,air),
        DesertMainOp::Box([17,10,1],[19,10,3],sandstone,sandstone),
        DesertMainOp::Set([18,10,0],sandstone_stairs_north),
        DesertMainOp::Set([18,10,4],sandstone_stairs_south),
        DesertMainOp::Set([16,10,2],sandstone_stairs_east),
        DesertMainOp::Set([20,10,2],sandstone_stairs_west),
        DesertMainOp::Box([8,0,0],[12,4,4],sandstone,air),
        DesertMainOp::Box([9,1,0],[11,3,4],air,air),
        DesertMainOp::Set([9,1,1],cut_sandstone),
        DesertMainOp::Set([9,2,1],cut_sandstone),
        DesertMainOp::Set([9,3,1],cut_sandstone),
        DesertMainOp::Set([10,3,1],cut_sandstone),
        DesertMainOp::Set([11,3,1],cut_sandstone),
        DesertMainOp::Set([11,2,1],cut_sandstone),
        DesertMainOp::Set([11,1,1],cut_sandstone),
        DesertMainOp::Box([4,1,1],[8,3,3],sandstone,air),
        DesertMainOp::Box([4,1,2],[8,2,2],air,air),
        DesertMainOp::Box([12,1,1],[16,3,3],sandstone,air),
        DesertMainOp::Box([12,1,2],[16,2,2],air,air),
        DesertMainOp::Box([5,4,5],[15,4,15],sandstone,sandstone),
        DesertMainOp::Box([9,4,9],[11,4,11],air,air),
        DesertMainOp::Box([8,1,8],[8,3,8],cut_sandstone,cut_sandstone),
        DesertMainOp::Box([12,1,8],[12,3,8],cut_sandstone,cut_sandstone),
        DesertMainOp::Box([8,1,12],[8,3,12],cut_sandstone,cut_sandstone),
        DesertMainOp::Box([12,1,12],[12,3,12],cut_sandstone,cut_sandstone),
        DesertMainOp::Box([1,1,5],[4,4,11],sandstone,sandstone),
        DesertMainOp::Box([16,1,5],[19,4,11],sandstone,sandstone),
        DesertMainOp::Box([6,7,9],[6,7,11],sandstone,sandstone),
        DesertMainOp::Box([14,7,9],[14,7,11],sandstone,sandstone),
        DesertMainOp::Box([5,5,9],[5,7,11],cut_sandstone,cut_sandstone),
        DesertMainOp::Box([15,5,9],[15,7,11],cut_sandstone,cut_sandstone),
        DesertMainOp::Set([5,5,10],air),
        DesertMainOp::Set([5,6,10],air),
        DesertMainOp::Set([6,6,10],air),
        DesertMainOp::Set([15,5,10],air),
        DesertMainOp::Set([15,6,10],air),
        DesertMainOp::Set([14,6,10],air),
        DesertMainOp::Box([2,4,4],[2,6,4],air,air),
        DesertMainOp::Box([18,4,4],[18,6,4],air,air),
        DesertMainOp::Set([2,4,5],sandstone_stairs_north),
        DesertMainOp::Set([2,3,4],sandstone_stairs_north),
        DesertMainOp::Set([18,4,5],sandstone_stairs_north),
        DesertMainOp::Set([18,3,4],sandstone_stairs_north),
        DesertMainOp::Box([1,1,3],[2,2,3],sandstone,sandstone),
        DesertMainOp::Box([18,1,3],[19,2,3],sandstone,sandstone),
        DesertMainOp::Set([1,1,2],sandstone),
        DesertMainOp::Set([19,1,2],sandstone),
        DesertMainOp::Set([1,2,2],sandstone_slab),
        DesertMainOp::Set([19,2,2],sandstone_slab),
        DesertMainOp::Set([2,1,2],sandstone_stairs_west),
        DesertMainOp::Set([18,1,2],sandstone_stairs_east),
        DesertMainOp::Box([4,3,5],[4,3,17],sandstone,sandstone),
        DesertMainOp::Box([16,3,5],[16,3,17],sandstone,sandstone),
        DesertMainOp::Box([3,1,5],[4,2,16],air,air),
        DesertMainOp::Box([15,1,5],[16,2,16],air,air),
        DesertMainOp::Set([4,1,5],cut_sandstone),
        DesertMainOp::Set([4,2,5],chiseled_sandstone),
        DesertMainOp::Set([16,1,5],cut_sandstone),
        DesertMainOp::Set([16,2,5],chiseled_sandstone),
        DesertMainOp::Set([4,1,7],cut_sandstone),
        DesertMainOp::Set([4,2,7],chiseled_sandstone),
        DesertMainOp::Set([16,1,7],cut_sandstone),
        DesertMainOp::Set([16,2,7],chiseled_sandstone),
        DesertMainOp::Set([4,1,9],cut_sandstone),
        DesertMainOp::Set([4,2,9],chiseled_sandstone),
        DesertMainOp::Set([16,1,9],cut_sandstone),
        DesertMainOp::Set([16,2,9],chiseled_sandstone),
        DesertMainOp::Set([4,1,11],cut_sandstone),
        DesertMainOp::Set([4,2,11],chiseled_sandstone),
        DesertMainOp::Set([16,1,11],cut_sandstone),
        DesertMainOp::Set([16,2,11],chiseled_sandstone),
        DesertMainOp::Set([4,1,13],cut_sandstone),
        DesertMainOp::Set([4,2,13],chiseled_sandstone),
        DesertMainOp::Set([16,1,13],cut_sandstone),
        DesertMainOp::Set([16,2,13],chiseled_sandstone),
        DesertMainOp::Set([4,1,15],cut_sandstone),
        DesertMainOp::Set([4,2,15],chiseled_sandstone),
        DesertMainOp::Set([16,1,15],cut_sandstone),
        DesertMainOp::Set([16,2,15],chiseled_sandstone),
        DesertMainOp::Set([4,1,17],cut_sandstone),
        DesertMainOp::Set([4,2,17],chiseled_sandstone),
        DesertMainOp::Set([16,1,17],cut_sandstone),
        DesertMainOp::Set([16,2,17],chiseled_sandstone),
        DesertMainOp::Set([10,0,7],orange_terracotta),
        DesertMainOp::Set([10,0,8],orange_terracotta),
        DesertMainOp::Set([9,0,9],orange_terracotta),
        DesertMainOp::Set([11,0,9],orange_terracotta),
        DesertMainOp::Set([8,0,10],orange_terracotta),
        DesertMainOp::Set([12,0,10],orange_terracotta),
        DesertMainOp::Set([7,0,10],orange_terracotta),
        DesertMainOp::Set([13,0,10],orange_terracotta),
        DesertMainOp::Set([9,0,11],orange_terracotta),
        DesertMainOp::Set([11,0,11],orange_terracotta),
        DesertMainOp::Set([10,0,12],orange_terracotta),
        DesertMainOp::Set([10,0,13],orange_terracotta),
        DesertMainOp::Set([10,0,10],blue_terracotta),
        DesertMainOp::Set([0,2,1],cut_sandstone),
        DesertMainOp::Set([0,2,2],orange_terracotta),
        DesertMainOp::Set([0,2,3],cut_sandstone),
        DesertMainOp::Set([0,3,1],cut_sandstone),
        DesertMainOp::Set([0,3,2],orange_terracotta),
        DesertMainOp::Set([0,3,3],cut_sandstone),
        DesertMainOp::Set([0,4,1],orange_terracotta),
        DesertMainOp::Set([0,4,2],chiseled_sandstone),
        DesertMainOp::Set([0,4,3],orange_terracotta),
        DesertMainOp::Set([0,5,1],cut_sandstone),
        DesertMainOp::Set([0,5,2],orange_terracotta),
        DesertMainOp::Set([0,5,3],cut_sandstone),
        DesertMainOp::Set([0,6,1],orange_terracotta),
        DesertMainOp::Set([0,6,2],chiseled_sandstone),
        DesertMainOp::Set([0,6,3],orange_terracotta),
        DesertMainOp::Set([0,7,1],orange_terracotta),
        DesertMainOp::Set([0,7,2],orange_terracotta),
        DesertMainOp::Set([0,7,3],orange_terracotta),
        DesertMainOp::Set([0,8,1],cut_sandstone),
        DesertMainOp::Set([0,8,2],cut_sandstone),
        DesertMainOp::Set([0,8,3],cut_sandstone),
        DesertMainOp::Set([20,2,1],cut_sandstone),
        DesertMainOp::Set([20,2,2],orange_terracotta),
        DesertMainOp::Set([20,2,3],cut_sandstone),
        DesertMainOp::Set([20,3,1],cut_sandstone),
        DesertMainOp::Set([20,3,2],orange_terracotta),
        DesertMainOp::Set([20,3,3],cut_sandstone),
        DesertMainOp::Set([20,4,1],orange_terracotta),
        DesertMainOp::Set([20,4,2],chiseled_sandstone),
        DesertMainOp::Set([20,4,3],orange_terracotta),
        DesertMainOp::Set([20,5,1],cut_sandstone),
        DesertMainOp::Set([20,5,2],orange_terracotta),
        DesertMainOp::Set([20,5,3],cut_sandstone),
        DesertMainOp::Set([20,6,1],orange_terracotta),
        DesertMainOp::Set([20,6,2],chiseled_sandstone),
        DesertMainOp::Set([20,6,3],orange_terracotta),
        DesertMainOp::Set([20,7,1],orange_terracotta),
        DesertMainOp::Set([20,7,2],orange_terracotta),
        DesertMainOp::Set([20,7,3],orange_terracotta),
        DesertMainOp::Set([20,8,1],cut_sandstone),
        DesertMainOp::Set([20,8,2],cut_sandstone),
        DesertMainOp::Set([20,8,3],cut_sandstone),
        DesertMainOp::Set([1,2,0],cut_sandstone),
        DesertMainOp::Set([2,2,0],orange_terracotta),
        DesertMainOp::Set([3,2,0],cut_sandstone),
        DesertMainOp::Set([1,3,0],cut_sandstone),
        DesertMainOp::Set([2,3,0],orange_terracotta),
        DesertMainOp::Set([3,3,0],cut_sandstone),
        DesertMainOp::Set([1,4,0],orange_terracotta),
        DesertMainOp::Set([2,4,0],chiseled_sandstone),
        DesertMainOp::Set([3,4,0],orange_terracotta),
        DesertMainOp::Set([1,5,0],cut_sandstone),
        DesertMainOp::Set([2,5,0],orange_terracotta),
        DesertMainOp::Set([3,5,0],cut_sandstone),
        DesertMainOp::Set([1,6,0],orange_terracotta),
        DesertMainOp::Set([2,6,0],chiseled_sandstone),
        DesertMainOp::Set([3,6,0],orange_terracotta),
        DesertMainOp::Set([1,7,0],orange_terracotta),
        DesertMainOp::Set([2,7,0],orange_terracotta),
        DesertMainOp::Set([3,7,0],orange_terracotta),
        DesertMainOp::Set([1,8,0],cut_sandstone),
        DesertMainOp::Set([2,8,0],cut_sandstone),
        DesertMainOp::Set([3,8,0],cut_sandstone),
        DesertMainOp::Set([17,2,0],cut_sandstone),
        DesertMainOp::Set([18,2,0],orange_terracotta),
        DesertMainOp::Set([19,2,0],cut_sandstone),
        DesertMainOp::Set([17,3,0],cut_sandstone),
        DesertMainOp::Set([18,3,0],orange_terracotta),
        DesertMainOp::Set([19,3,0],cut_sandstone),
        DesertMainOp::Set([17,4,0],orange_terracotta),
        DesertMainOp::Set([18,4,0],chiseled_sandstone),
        DesertMainOp::Set([19,4,0],orange_terracotta),
        DesertMainOp::Set([17,5,0],cut_sandstone),
        DesertMainOp::Set([18,5,0],orange_terracotta),
        DesertMainOp::Set([19,5,0],cut_sandstone),
        DesertMainOp::Set([17,6,0],orange_terracotta),
        DesertMainOp::Set([18,6,0],chiseled_sandstone),
        DesertMainOp::Set([19,6,0],orange_terracotta),
        DesertMainOp::Set([17,7,0],orange_terracotta),
        DesertMainOp::Set([18,7,0],orange_terracotta),
        DesertMainOp::Set([19,7,0],orange_terracotta),
        DesertMainOp::Set([17,8,0],cut_sandstone),
        DesertMainOp::Set([18,8,0],cut_sandstone),
        DesertMainOp::Set([19,8,0],cut_sandstone),
        DesertMainOp::Box([8,4,0],[12,6,0],cut_sandstone,cut_sandstone),
        DesertMainOp::Set([8,6,0],air),
        DesertMainOp::Set([12,6,0],air),
        DesertMainOp::Set([9,5,0],orange_terracotta),
        DesertMainOp::Set([10,5,0],chiseled_sandstone),
        DesertMainOp::Set([11,5,0],orange_terracotta),
        DesertMainOp::Box([8,-14,8],[12,-11,12],cut_sandstone,cut_sandstone),
        DesertMainOp::Box([8,-10,8],[12,-10,12],chiseled_sandstone,chiseled_sandstone),
        DesertMainOp::Box([8,-9,8],[12,-9,12],cut_sandstone,cut_sandstone),
        DesertMainOp::Box([8,-8,8],[12,-1,12],sandstone,sandstone),
        DesertMainOp::Box([9,-11,9],[11,-1,11],air,air),
        DesertMainOp::Set([10,-11,10],stone_pressure_plate),
        DesertMainOp::Box([9,-13,9],[11,-13,11],tnt,air),
        DesertMainOp::Set([8,-11,10],air),
        DesertMainOp::Set([8,-10,10],air),
        DesertMainOp::Set([7,-10,10],chiseled_sandstone),
        DesertMainOp::Set([7,-11,10],cut_sandstone),
        DesertMainOp::Set([12,-11,10],air),
        DesertMainOp::Set([12,-10,10],air),
        DesertMainOp::Set([13,-10,10],chiseled_sandstone),
        DesertMainOp::Set([13,-11,10],cut_sandstone),
        DesertMainOp::Set([10,-11,8],air),
        DesertMainOp::Set([10,-10,8],air),
        DesertMainOp::Set([10,-10,7],chiseled_sandstone),
        DesertMainOp::Set([10,-11,7],cut_sandstone),
        DesertMainOp::Set([10,-11,12],air),
        DesertMainOp::Set([10,-10,12],air),
        DesertMainOp::Set([10,-10,13],chiseled_sandstone),
        DesertMainOp::Set([10,-11,13],cut_sandstone),
    ])
}

fn desert_cellar_stairs(assets:&WorldgenAssets,stair_coin:bool)->GenerationResult<Vec<DesertCellarOp>>{
    let t=&assets.transforms;
    let sand=default_state(t,"minecraft:sand")?;
    let sandstone=default_state(t,"minecraft:sandstone")?;
    let sandstone_stairs_counterclockwise_90=t.rotate(default_state(t,"minecraft:sandstone_stairs")?,BlockRotation::Counterclockwise90).ok_or_else(||invalid("pyramid stair rotation"))?;
    Ok(vec![
        DesertCellarOp::Set([13,-1,17],sandstone_stairs_counterclockwise_90),
        DesertCellarOp::Set([14,-2,17],sandstone_stairs_counterclockwise_90),
        DesertCellarOp::Set([15,-3,17],sandstone_stairs_counterclockwise_90),
        DesertCellarOp::Set([12,0,17],sand),
        DesertCellarOp::Set([13,0,17],sand),
        DesertCellarOp::Set([14,0,17],sand),
        DesertCellarOp::Set([15,0,17],sand),
        DesertCellarOp::Set([16,0,17],sand),
        DesertCellarOp::Set([14,-1,17],sand),
        DesertCellarOp::Set([15,-1,17],if stair_coin{sand}else{sandstone}),
        DesertCellarOp::Set([16,-1,17],if stair_coin{sandstone}else{sand}),
        DesertCellarOp::Set([15,-2,17],sand),
        DesertCellarOp::Set([16,-2,17],sandstone),
        DesertCellarOp::Set([16,-3,17],sand),
    ])
}

fn desert_cellar_room(assets:&WorldgenAssets)->GenerationResult<Vec<DesertCellarOp>>{
    let t=&assets.transforms;
    let blue_terracotta=default_state(t,"minecraft:blue_terracotta")?;
    let chiseled_sandstone=default_state(t,"minecraft:chiseled_sandstone")?;
    let cut_sandstone=default_state(t,"minecraft:cut_sandstone")?;
    let orange_terracotta=default_state(t,"minecraft:orange_terracotta")?;
    Ok(vec![
        DesertCellarOp::Box([13,-3,10],[13,-3,15],cut_sandstone,cut_sandstone,true),
        DesertCellarOp::Box([19,-3,10],[19,-3,15],cut_sandstone,cut_sandstone,true),
        DesertCellarOp::Box([13,-3,10],[19,-3,11],cut_sandstone,cut_sandstone,true),
        DesertCellarOp::Box([13,-3,16],[19,-3,16],cut_sandstone,cut_sandstone,true),
        DesertCellarOp::Box([13,-2,10],[13,-2,15],chiseled_sandstone,chiseled_sandstone,true),
        DesertCellarOp::Box([19,-2,10],[19,-2,15],chiseled_sandstone,chiseled_sandstone,true),
        DesertCellarOp::Box([13,-2,10],[19,-2,11],chiseled_sandstone,chiseled_sandstone,true),
        DesertCellarOp::Box([13,-2,16],[19,-2,16],chiseled_sandstone,chiseled_sandstone,true),
        DesertCellarOp::Box([13,-1,10],[13,-1,15],cut_sandstone,cut_sandstone,true),
        DesertCellarOp::Box([19,-1,10],[19,-1,15],cut_sandstone,cut_sandstone,true),
        DesertCellarOp::Box([13,-1,10],[19,-1,11],cut_sandstone,cut_sandstone,true),
        DesertCellarOp::Box([13,-1,16],[19,-1,16],cut_sandstone,cut_sandstone,true),
        DesertCellarOp::Candidate([14,-3,11],[18,-1,15]),
        DesertCellarOp::Roof([14,0,11],[18,0,15]),
        DesertCellarOp::Set([16,-4,13],blue_terracotta),
        DesertCellarOp::Set([17,-4,12],orange_terracotta),
        DesertCellarOp::Set([17,-4,14],orange_terracotta),
        DesertCellarOp::Set([15,-4,12],orange_terracotta),
        DesertCellarOp::Set([15,-4,14],orange_terracotta),
        DesertCellarOp::Set([18,-4,13],orange_terracotta),
        DesertCellarOp::Set([14,-4,13],orange_terracotta),
        DesertCellarOp::Set([16,-4,15],orange_terracotta),
        DesertCellarOp::Set([16,-4,11],orange_terracotta),
        DesertCellarOp::Set([19,-4,13],orange_terracotta),
        DesertCellarOp::Candidate([19,-3,13],[19,-3,13]),
        DesertCellarOp::Candidate([19,-2,13],[19,-2,13]),
        DesertCellarOp::Set([20,-3,13],cut_sandstone),
        DesertCellarOp::Set([20,-2,13],chiseled_sandstone),
        DesertCellarOp::Set([13,-4,13],orange_terracotta),
        DesertCellarOp::Candidate([13,-3,13],[13,-3,13]),
        DesertCellarOp::Candidate([13,-2,13],[13,-2,13]),
        DesertCellarOp::Set([12,-3,13],cut_sandstone),
        DesertCellarOp::Set([12,-2,13],chiseled_sandstone),
        DesertCellarOp::Set([16,-4,16],orange_terracotta),
        DesertCellarOp::Candidate([16,-3,16],[16,-3,16]),
        DesertCellarOp::Candidate([16,-2,16],[16,-2,16]),
        DesertCellarOp::Set([16,-4,10],orange_terracotta),
        DesertCellarOp::Candidate([16,-3,10],[16,-3,10]),
        DesertCellarOp::Candidate([16,-2,10],[16,-2,10]),
        DesertCellarOp::Set([16,-3,9],cut_sandstone),
        DesertCellarOp::Set([16,-2,9],chiseled_sandstone),
    ])
}


#[derive(Debug,Clone,Copy)]
pub struct DesertPyramidStart{anchor:[i32;2],direction:PieceDirection}
#[derive(Debug,Clone,Copy,Default)]
pub struct DesertPyramidProgress{
    /// Native HPos and actual moved bounding-box origin differ by 0..2.
    pub height_position:Option<i32>,pub origin_y:Option<i32>,pub chests:[bool;4],
}
#[derive(Debug,Clone)]
pub struct DesertChestIntent{pub direction_id:usize,pub loot:LootAssignment}
#[derive(Debug,Clone,Copy)]
pub struct DesertArchaeologyIntent{pub position:[i32;3],pub loot_table:&'static str,pub loot_seed:i64}
#[derive(Debug)]
pub struct DesertPyramidMain{
    start:DesertPyramidStart,clip:ChunkClip,progress:DesertPyramidProgress,origin:[i32;3],
    pub blocks:Vec<BlockPlacement>,pub chests:Vec<DesertChestIntent>,pending:BTreeSet<usize>,
}
#[derive(Debug)]
pub struct DesertPyramidCellar{
    pub blocks:Vec<BlockPlacement>,pub archaeology_blocks:Vec<BlockPlacement>,pub archaeology:Vec<DesertArchaeologyIntent>,
    pub progress:DesertPyramidProgress,
}
impl DesertPyramidStart{
    pub fn selected_start(assets:&WorldgenAssets,seed:i64,cx:i32,cz:i32,sea:i32,column_can_be_valid:bool,
        mut first_occupied:impl FnMut(i32,i32)->GenerationResult<i32>)->GenerationResult<Option<Self>>{
        structure_definition(assets,"minecraft:desert_pyramid","minecraft:desert_pyramid")?;
        if !column_can_be_valid{return Ok(None);}
        let[x,z]=dimension_chunk_origin(cx,cz)?;
        let x2=add(x,21)?;let z2=add(z,21)?;
        let mut low=i32::MAX;
        for(a,b)in[(x,z),(x,z2),(x2,z),(x2,z2)]{low=low.min(first_occupied(a,b)?);}
        if low<sea{return Ok(None);}
        let mut rng=LegacyWorldgenRandom::for_structure(seed,cx,cz);
        Ok(Some(Self{anchor:[x,z],direction:PieceDirection::random(&mut rng)?}))
    }
    /// DesertPyramidPiece.postProcess consumes decoration nextInt(3)
    /// even when HPos is already persisted. The lowest ground search
    /// covers the full piece, not only the current chunk.
    pub fn begin_chunk(&self,assets:&WorldgenAssets,clip:ChunkClip,mut progress:DesertPyramidProgress,
        mut next_int:impl FnMut(u32)->GenerationResult<u32>,
        mut height:impl FnMut(StructureHeightmap,i32,i32)->GenerationResult<i32>,
        mut support:impl FnMut([i32;3])->GenerationResult<StructureSupportBlock>)->GenerationResult<DesertPyramidMain>{
        let draw=next_int(3)?;require(draw<3,"invalid native desert decoration draw")?;
        let[x,z]=self.anchor;
        let origin_y=match(progress.height_position,progress.origin_y){
            (Some(h),Some(y)) if h>=0=>{require((0..=2).contains(&(i64::from(h)-i64::from(y))),"invalid persisted pyramid ground")?;y}
            (None,None)|(Some(_),Some(_))=>{
                let mut lowest=clip.max_y_exclusive;
                for zz in z..=add(z,20)?{for xx in x..=add(x,20)?{
                    let h=height(StructureHeightmap::MotionBlockingNoLeaves,xx,zz)?;
                    require(h>=clip.min_y&&h<=clip.max_y_exclusive,"desert heightmap outside dimension")?;
                    lowest=lowest.min(h);
                }}
                let y=add(lowest,-(draw as i32))?;progress.height_position=Some(lowest);progress.origin_y=Some(y);y
            }
            _=>return Err(invalid("partial persisted pyramid ground")),
        };
        let origin=[x,origin_y,z];let t=&assets.transforms;
        let mut blocks=Vec::new();
        let mut put=|local:[i32;3],state:u32|->GenerationResult<()>{
            let p=self.direction.world(origin,21,21,local)?;
            if clip.contains(p){blocks.push(BlockPlacement{position:p,state:self.direction.state(t,state)?,operation:BlockPlanOperation::Set});}
            Ok(())
        };
        for op in desert_main_geometry(assets)?{
            match op{
                DesertMainOp::Set(p,state)=>put(p,state)?,
                DesertMainOp::Box(a,b,outer,inner)=>{
                    for y in a[1]..=b[1]{for x in a[0]..=b[0]{for z in a[2]..=b[2]{
                        let edge=x==a[0]||x==b[0]||y==a[1]||y==b[1]||z==a[2]||z==b[2];
                        put([x,y,z],if edge{outer}else{inner})?;
                    }}}
                }
                DesertMainOp::SupportGrid(state)=>{
                    for x in 0..=20{for z in 0..=20{
                        let mut local=[x,-5,z];let mut p=self.direction.world(origin,21,21,local)?;
                        if !clip.contains(p){continue;}
                        while p[1]>clip.min_y+1{
                            let prior=support(p)?;let name=state_name(t,prior.state)?;
                            if !prior.liquid&&!matches!(name,"minecraft:air"|"minecraft:cave_air"|"minecraft:void_air"
                                |"minecraft:glow_lichen"|"minecraft:seagrass"|"minecraft:tall_seagrass"){break;}
                            put(local,state)?;local[1]-=1;p[1]-=1;
                        }
                    }}
                }
            }
        }
        let mut chests=Vec::new();let mut pending=BTreeSet::new();
        // Direction.Plane.HORIZONTAL traversal NORTH,EAST,SOUTH,WEST;
        // native persistent Direction.get2DDataValue is 2,3,0,1.
        for(index,local)in[(2,[10,-11,8]),(3,[12,-11,10]),(0,[10,-11,12]),(1,[8,-11,10])]{
            let p=self.direction.world(origin,21,21,local)?;
            if !progress.chests[index]&&clip.contains(p){
                chests.push(DesertChestIntent{direction_id:index,loot:LootAssignment{position:p,loot_table:"minecraft:chests/desert_pyramid"}});
                pending.insert(index);
            }
        }
        Ok(DesertPyramidMain{start:*self,clip,progress,origin,blocks,chests,pending})
    }
}
impl DesertPyramidMain{
    /// Consume real native createChest results in their original order.
    /// The native owner handles reorientation/BE creation and conditionally
    /// consumes decoration RNG nextLong. Do not manufacture success.
    pub fn complete_chest(&mut self,direction_id:usize,position:[i32;3],placed:bool)->GenerationResult<()>{
        let next=self.chests.iter().find(|row|self.pending.contains(&row.direction_id))
            .ok_or_else(||invalid("no pending desert chest"))?;
        require(next.direction_id==direction_id&&next.loot.position==position,"desert chest receipt mismatch")?;
        self.progress.chests[direction_id]=placed;self.pending.remove(&direction_id);Ok(())
    }
    /// Invoke after the main blocks and all actual chest attempts. The
    /// cellar's stair boolean and roof floats come from WorldGenLevel's
    /// random source (not the structure decoration random source).
    pub fn finish_cellar(self,assets:&WorldgenAssets,world_seed:i64,stair_coin:bool,
        mut world_next_float:impl FnMut()->GenerationResult<f32>,
        mut terrain:impl FnMut([i32;3])->GenerationResult<u32>)->GenerationResult<DesertPyramidCellar>{
        require(self.pending.is_empty(),"desert chest receipts still pending")?;
        let t=&assets.transforms;let sand=default_state(t,"minecraft:sand")?;
        let sandstone=default_state(t,"minecraft:sandstone")?;let suspicious=default_state(t,"minecraft:suspicious_sand")?;
        let mut ops=desert_cellar_stairs(assets,stair_coin)?;ops.extend(desert_cellar_room(assets)?);
        let mut out=DesertPyramidCellar{blocks:Vec::new(),archaeology_blocks:Vec::new(),archaeology:Vec::new(),progress:self.progress};
        let mut candidates=BTreeSet::<(i32,i32,i32)>::new();let mut roof_pick=None;
        let world=|p|self.start.direction.world(self.origin,21,21,p);
        let mut staged=BTreeMap::<[i32;3],u32>::new();
        fn emit(out:&mut Vec<BlockPlacement>,staged:&mut BTreeMap<[i32;3],u32>,p:[i32;3],state:u32){
            staged.insert(p,state);out.push(BlockPlacement{position:p,state,operation:BlockPlanOperation::Set});
        }
        for op in ops{
            match op{
                DesertCellarOp::Set(p,state)=>{
                    let p=world(p)?;if self.clip.contains(p){emit(&mut out.blocks,&mut staged,p,self.start.direction.state(t,state)?);}
                }
                DesertCellarOp::Box(a,b,outer,inner,skip_air)=>{
                    let outer=self.start.direction.state(t,outer)?;let inner=self.start.direction.state(t,inner)?;
                    for y in a[1]..=b[1]{for x in a[0]..=b[0]{for z in a[2]..=b[2]{
                        let p=world([x,y,z])?;if !self.clip.contains(p){continue;}
                        if skip_air{
                            let old=if let Some(&v)=staged.get(&p){v}else{terrain(p)?};
                            if matches!(state_name(t,old)?,"minecraft:air"|"minecraft:cave_air"|"minecraft:void_air"){continue;}
                        }
                        let edge=x==a[0]||x==b[0]||y==a[1]||y==b[1]||z==a[2]||z==b[2];
                        emit(&mut out.blocks,&mut staged,p,if edge{outer}else{inner});
                    }}}
                }
                DesertCellarOp::Candidate(a,b)=>{
                    for y in a[1]..=b[1]{for x in a[0]..=b[0]{for z in a[2]..=b[2]{
                        let [x,y,z]=world([x,y,z])?;candidates.insert((y,z,x));
                    }}}
                }
                DesertCellarOp::Roof(a,b)=>{
                    for x in a[0]..=b[0]{for z in a[2]..=b[2]{
                        let f=world_next_float()?;require(f.is_finite()&&(0.0..1.0).contains(&f),"invalid native cellar roof random float")?;
                        let p=world([x,a[1],z])?;
                        if self.clip.contains(p){emit(&mut out.blocks,&mut staged,p,if f<0.33{sandstone}else{sand});}
                    }}
                    let mut root=LegacyWorldgenRandom::from_seed(world_seed);
                    let mut rng=LegacyWorldgenRandom::from_seed(root.next_long()^template_position_seed(world(a)?));
                    let x=rng.next_between(a[0],b[0])?;let z=rng.next_between(a[2],b[2])?;
                    require(roof_pick.is_none(),"duplicate desert roof candidate")?;
                    roof_pick=Some(world([x,a[1],z])?);
                }
            }
        }
        // Structure.afterPlace: sort unique candidates by Vec3i.compareTo
        // (Y,Z,X), shuffle with world-seeded positional RNG at piece bbox
        // center, then choose 5..7 (nextInt(5,8), exclusive upper bound).
        let center=shifted(self.origin,[10,7,10])?;
        let mut root=LegacyWorldgenRandom::from_seed(world_seed);
        let mut rng=LegacyWorldgenRandom::from_seed(root.next_long()^template_position_seed(center));
        let mut positions:Vec<_>=candidates.into_iter().map(|(y,z,x)|[x,y,z]).collect();
        for n in (2..=positions.len()).rev(){let i=rng.next_int(n as u32)?as usize;positions.swap(n-1,i);}
        let count=positions.len().min(5+rng.next_int(3)?as usize);
        let mut brush=|p:[i32;3]|{
            let [x,y,z]=p;
            let packed=((i64::from(x)&0x3ffffff)<<38)|((i64::from(z)&0x3ffffff)<<12)|(i64::from(y)&0xfff);
            out.archaeology_blocks.push(BlockPlacement{position:p,state:suspicious,operation:BlockPlanOperation::Set});
            out.archaeology.push(DesertArchaeologyIntent{position:p,loot_table:"minecraft:archaeology/desert_pyramid",loot_seed:packed});
        };
        let roof=roof_pick.ok_or_else(||invalid("missing actual desert roof candidate"))?;
        if self.clip.contains(roof){brush(roof);}
        for &p in &positions[..count]{if self.clip.contains(p){brush(p);}}
        // All remaining locations are ordinary sand in the same shuffled
        // order. Selection count is global, then clipping is applied.
        for &p in &positions[count..]{if self.clip.contains(p){
            out.archaeology_blocks.push(BlockPlacement{position:p,state:sand,operation:BlockPlanOperation::Set});
        }}
        Ok(out)
    }
}


impl JungleLootIntent{
    /// After a genuine new native dispenser BE creation, use the same
    /// live decoration RNG nextLong; chest orientation remains the native
    /// StructurePiece.reorient action, not a fixed-direction substitute.
    pub fn stamp_created_container(&self,nbt:&mut NbtCompound,next_long:impl FnOnce()->i64)->GenerationResult<()>{
        if self.dispenser_state.is_none(){
            return LootAssignment{position:self.position,loot_table:self.loot_table}.stamp_created_chest(nbt,next_long);
        }
        require(nbt.get_str("id")==Some("minecraft:dispenser")&&nbt.get_int("x")==Some(self.position[0])
            &&nbt.get_int("y")==Some(self.position[1])&&nbt.get_int("z")==Some(self.position[2]),"new native dispenser identity")?;
        use arrow_protocol::nbt::NbtTag;
        require(nbt.get("LootTable").is_none()&&nbt.get("LootTableSeed").is_none()
            &&nbt.get("Items").is_none_or(|v|matches!(v,NbtTag::List(items)if items.is_empty())),"loot already set or dispenser nonempty")?;
        let seed=next_long();nbt.insert("LootTable",NbtTag::String(self.loot_table.to_owned()));
        if seed!=0{nbt.insert("LootTableSeed",NbtTag::Long(seed));}
        Ok(())
    }
}
impl DesertArchaeologyIntent{
    /// BrushableBlockEntity.setLootTable's exact positional seed, applied
    /// only to the actual newly created matching native block entity.
    pub fn stamp_created_brushable(&self,nbt:&mut NbtCompound)->GenerationResult<()>{
        require(nbt.get_str("id")==Some("minecraft:brushable_block")&&nbt.get_int("x")==Some(self.position[0])
            &&nbt.get_int("y")==Some(self.position[1])&&nbt.get_int("z")==Some(self.position[2]),"new native brushable block identity")?;
        use arrow_protocol::nbt::NbtTag;
        require(nbt.get("LootTable").is_none()&&nbt.get("LootTableSeed").is_none(),"brushable loot already set")?;
        nbt.insert("LootTable",NbtTag::String(self.loot_table.to_owned()));
        if self.loot_seed!=0{nbt.insert("LootTableSeed",NbtTag::Long(self.loot_seed));}
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worldgen_p1::BeardifierDensity;
    use arrow_protocol::nbt::NbtTag;
    use std::path::{Path, PathBuf};
    use std::sync::OnceLock;

    fn resolve_generated_dir() -> PathBuf {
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
        static ASSETS: OnceLock<WorldgenAssets> = OnceLock::new();
        ASSETS.get_or_init(|| {
            let gen_dir = resolve_generated_dir();
            WorldgenAssets::load(&gen_dir.join("server.jar"), &gen_dir.join("reports"))
                .expect("pinned MC 26.3 WorldgenAssets must load cleanly")
        })
    }

    fn nether_seed_12345() -> &'static NetherGenerator<'static> {
        static NETHER: OnceLock<NetherGenerator<'static>> = OnceLock::new();
        NETHER.get_or_init(|| {
            NetherGenerator::new(pinned_assets(), 12345)
                .expect("NetherGenerator(12345) must initialize")
        })
    }

    fn end_seed_12345() -> &'static EndGenerator<'static> {
        static END: OnceLock<EndGenerator<'static>> = OnceLock::new();
        END.get_or_init(|| {
            EndGenerator::new(pinned_assets(), 12345)
                .expect("EndGenerator(12345) must initialize")
        })
    }

    fn block_name<'a>(assets: &'a WorldgenAssets, state: u32) -> &'a str {
        assets
            .transforms
            .describe(state)
            .expect("block state must exist in official MC 26.3 registry")
            .name
            .as_str()
    }

    fn block_prop<'a>(assets: &'a WorldgenAssets, state: u32, key: &str) -> &'a str {
        assets
            .transforms
            .describe(state)
            .expect("block state must exist in official MC 26.3 registry")
            .properties
            .get(key)
            .map(String::as_str)
            .expect("expected block property")
    }

    fn new_be_nbt(id: &str, pos: [i32; 3]) -> NbtCompound {
        let mut nbt = NbtCompound::new();
        nbt.insert("id", NbtTag::String(id.to_owned()));
        nbt.insert("x", NbtTag::Int(pos[0]));
        nbt.insert("y", NbtTag::Int(pos[1]));
        nbt.insert("z", NbtTag::Int(pos[2]));
        nbt
    }

    fn chunks_for_bounds(min_x: i32, max_x: i32, min_z: i32, max_z: i32) -> Vec<(i32, i32)> {
        let mut out = Vec::new();
        for cx in min_x.div_euclid(16)..=max_x.div_euclid(16) {
            for cz in min_z.div_euclid(16)..=max_z.div_euclid(16) {
                out.push((cx, cz));
            }
        }
        out
    }

    fn piece_covering_chunks(
        assets: &WorldgenAssets,
        piece: &TemplatePiecePlan,
    ) -> Vec<(i32, i32)> {
        let template = assets
            .templates
            .get(&piece.template)
            .expect("template must exist in pinned server.jar");
        let a = piece
            .transform
            .block([0, 0, 0])
            .expect("template origin corner");
        let b = piece
            .transform
            .block([
                template.size[0] - 1,
                template.size[1] - 1,
                template.size[2] - 1,
            ])
            .expect("template far corner");
        chunks_for_bounds(a[0].min(b[0]), a[0].max(b[0]), a[2].min(b[2]), a[2].max(b[2]))
    }

    #[test]
    fn wg43_nether_generator_bedrock_terrain_biomes_and_determinism() {
        let assets = pinned_assets();
        let settings = nether_settings(assets).expect("official MC 26.3 nether settings");
        assert_eq!(settings.min_y, 0);
        assert_eq!(settings.height, 128);
        assert_eq!(settings.sea_level, 32);
        assert!(settings.legacy_random_source);
        assert!(!settings.disable_mob_generation);

        // Exact 5 Nether biome preset centers + nonfinite fail-closed.
        let mut sampler = NetherBiomeSampler::default();
        assert_eq!(sampler.find(0.0, 0.0).unwrap(), "minecraft:nether_wastes");
        assert_eq!(
            sampler.find(0.0, -0.5).unwrap(),
            "minecraft:soul_sand_valley"
        );
        assert_eq!(sampler.find(0.4, 0.0).unwrap(), "minecraft:crimson_forest");
        assert_eq!(sampler.find(0.0, 0.5).unwrap(), "minecraft:warped_forest");
        assert_eq!(sampler.find(-0.5, 0.0).unwrap(), "minecraft:basalt_deltas");
        assert!(sampler.find(f32::NAN, 0.0).is_err());
        assert!(sampler.find(0.0, f32::INFINITY).is_err());

        let nether = nether_seed_12345();
        assert!(nether.compiled_density_graph().node_count() > 0);
        assert!(!nether.compiled_density_graph().has_aquifers());

        let chunk_a = nether.generate_chunk(0, 0).expect("nether chunk (0,0)");
        let chunk_b = nether
            .generate_chunk(0, 0)
            .expect("nether chunk (0,0) repeat");
        let fresh_nether = NetherGenerator::new(assets, 12345).expect("fresh nether(12345)");
        let chunk_fresh = fresh_nether
            .generate_chunk(0, 0)
            .expect("fresh nether chunk (0,0)");
        let empty_beard = BeardifierDensity::from_actual_pieces(Vec::new(), Vec::new());
        let chunk_beard = nether
            .generate_chunk_with_structures(0, 0, &empty_beard)
            .expect("nether chunk with empty beardifier");

        assert_eq!(chunk_a.kind(), DimensionKind::Nether);
        assert_eq!(chunk_a.chunk(), (0, 0));
        assert_eq!(chunk_a.min_y(), 0);
        assert_eq!(chunk_a.height(), 256);
        assert!(chunk_a.end_crystal_intents().is_empty());

        // Determinism across repeated calls, fresh generator, and empty beardifier.
        for s in 0..16usize {
            let sec_a = chunk_a.block_section(s).expect("nether block section");
            assert_eq!(sec_a.len(), 4096);
            assert_eq!(sec_a, chunk_b.block_section(s).unwrap());
            assert_eq!(sec_a, chunk_fresh.block_section(s).unwrap());
            assert_eq!(sec_a, chunk_beard.block_section(s).unwrap());

            let bio_a = chunk_a.biome_section(s).expect("nether biome section");
            assert_eq!(bio_a.len(), 64);
            assert_eq!(bio_a, chunk_b.biome_section(s).unwrap());
            assert_eq!(bio_a, chunk_fresh.biome_section(s).unwrap());
            for biome in bio_a {
                assert!(
                    DimensionKind::Nether.biome_ids().contains(&biome.as_str()),
                    "unexpected nether biome {biome}"
                );
            }
        }
        assert!(chunk_a.block_section(16).is_none());
        assert!(chunk_a.biome_section(16).is_none());

        let air = default_state(&assets.transforms, "minecraft:air").unwrap();
        let bedrock = default_state(&assets.transforms, "minecraft:bedrock").unwrap();
        let netherrack = default_state(&assets.transforms, "minecraft:netherrack").unwrap();
        let lava = default_state(&assets.transforms, "minecraft:lava").unwrap();

        // Physical bounds 0..256: sections 8..16 (y=128..256) are strictly air.
        for s in 8..16usize {
            assert!(
                chunk_a
                    .block_section(s)
                    .unwrap()
                    .iter()
                    .all(|&state| state == air),
                "nether y>=128 section {s} must be pure air"
            );
        }
        assert!(chunk_a.block([0, -1, 0]).is_err());
        assert!(chunk_a.block([0, 256, 0]).is_err());
        assert!(chunk_a.block([16, 64, 0]).is_err());

        // Bedrock floor y=0 (256/256) and bedrock ceiling y=127 (256/256).
        let mut floor_bedrock = 0usize;
        let mut ceil_bedrock = 0usize;
        let mut floor_band_bedrock = 0usize;
        let mut ceil_band_bedrock = 0usize;
        let mut netherrack_count = 0usize;
        let mut lava_below_sea = 0usize;
        for lx in 0..16 {
            for lz in 0..16 {
                if chunk_a.block([lx, 0, lz]).unwrap() == bedrock {
                    floor_bedrock += 1;
                }
                if chunk_a.block([lx, 127, lz]).unwrap() == bedrock {
                    ceil_bedrock += 1;
                }
                for y in 1..=4 {
                    if chunk_a.block([lx, y, lz]).unwrap() == bedrock {
                        floor_band_bedrock += 1;
                    }
                }
                for y in 123..=126 {
                    if chunk_a.block([lx, y, lz]).unwrap() == bedrock {
                        ceil_band_bedrock += 1;
                    }
                }
                for y in 1..127 {
                    let st = chunk_a.block([lx, y, lz]).unwrap();
                    if st == netherrack {
                        netherrack_count += 1;
                    } else if st == lava && y < 32 {
                        lava_below_sea += 1;
                    }
                }
            }
        }
        assert_eq!(floor_bedrock, 256, "nether y=0 must be solid bedrock");
        assert_eq!(ceil_bedrock, 256, "nether y=127 must be solid bedrock");
        assert!(
            floor_band_bedrock > 0 && floor_band_bedrock < 1024,
            "nether y=1..=4 bedrock gradient expected, got {floor_band_bedrock}"
        );
        assert!(
            ceil_band_bedrock > 0 && ceil_band_bedrock < 1024,
            "nether y=123..=126 bedrock gradient expected, got {ceil_band_bedrock}"
        );
        assert!(
            netherrack_count > 1000,
            "expected substantial netherrack in nether chunk, got {netherrack_count}"
        );

        // Ensure lava ocean (< y=32) appears in chunk (0,0) or via fast column scan -> full chunk generation.
        if lava_below_sea == 0 {
            let mut lava_chunk_coord = None;
            'lava_scan: for cx in (-24..=24).step_by(2) {
                for cz in (-24..=24).step_by(2) {
                    let probe = nether
                        .base_column(cx * 16 + 8, cz * 16 + 8)
                        .expect("nether lava probe base_column");
                    if probe[1..32].contains(&lava) {
                        lava_chunk_coord = Some((cx, cz));
                        break 'lava_scan;
                    }
                }
            }
            let (lcx, lcz) = lava_chunk_coord.expect("must locate a Nether lava sea chunk");
            let c = nether
                .generate_chunk(lcx, lcz)
                .expect("nether lava sea chunk");
            let bx = lcx * 16;
            let bz = lcz * 16;
            for lx in 0..16 {
                for lz in 0..16 {
                    for y in 1..32 {
                        if c.block([bx + lx, y, bz + lz]).unwrap() == lava {
                            lava_below_sea += 1;
                        }
                    }
                }
            }
        }
        assert!(
            lava_below_sea > 0,
            "expected nether lava sea below y=32 across sampled chunks"
        );

        // base_column spans physical 0..256 with air above noise height 128.
        let col = nether.base_column(0, 0).expect("nether base_column");
        assert_eq!(col.len(), 256);
        assert!(col[128..256].iter().all(|&s| s == air));

        // Different seed produces genuinely distinct terrain.
        let other_nether = NetherGenerator::new(assets, 99999).expect("nether(99999)");
        let chunk_other = other_nether.generate_chunk(0, 0).expect("nether(99999) (0,0)");
        let any_diff = (0..8usize)
            .any(|s| chunk_a.block_section(s).unwrap() != chunk_other.block_section(s).unwrap());
        assert!(any_diff, "different Nether seeds must produce different terrain");

        // Wide biome distribution across Nether world produces all 5 Nether biomes.
        let mut seen_biomes = BTreeSet::new();
        for qx in (-320..=320).step_by(32) {
            for qz in (-320..=320).step_by(32) {
                let biome = nether.sample_biome(qx, 16, qz).expect("nether sample_biome");
                seen_biomes.insert(biome);
            }
        }
        for expected in DimensionKind::Nether.biome_ids() {
            assert!(
                seen_biomes.contains(expected),
                "expected Nether biome {expected} in world distribution, got {seen_biomes:?}"
            );
        }

        // Fail-closed guards: horizontal world bound & DimensionChunk::from_postimage validation.
        assert!(nether.generate_chunk(2_000_000, 0).is_err());
        let bad_sections = vec![vec![air; 4096]; 15];
        let good_biomes = vec![vec!["minecraft:nether_wastes".to_owned(); 64]; 16];
        assert!(
            DimensionChunk::from_postimage(assets, DimensionKind::Nether, 0, 0, bad_sections, good_biomes)
                .is_err()
        );
        let good_sections = vec![vec![air; 4096]; 16];
        let cross_dim_biomes = vec![vec!["minecraft:the_end".to_owned(); 64]; 16];
        assert!(DimensionChunk::from_postimage(
            assets,
            DimensionKind::Nether,
            0,
            0,
            good_sections,
            cross_dim_biomes
        )
        .is_err());
    }

    #[test]
    fn wg43_end_generator_islands_erosion_routing_and_determinism() {
        let assets = pinned_assets();
        let settings = end_settings(assets).expect("official MC 26.3 end settings");
        assert_eq!(settings.min_y, 0);
        assert_eq!(settings.height, 128);
        assert_eq!(settings.sea_level, 0);
        assert!(settings.legacy_random_source);
        assert!(settings.disable_mob_generation);

        let end = end_seed_12345();
        assert!(end.compiled_density_graph().node_count() > 0);
        assert!(!end.compiled_density_graph().has_aquifers());

        // Main island chunk (0,0): central radius^2 <= 4096 -> strictly minecraft:the_end, no spikes.
        let chunk_a = end.generate_chunk(0, 0).expect("end chunk (0,0)");
        let chunk_b = end.generate_chunk(0, 0).expect("end chunk (0,0) repeat");
        let fresh_end = EndGenerator::new(assets, 12345).expect("fresh end(12345)");
        let chunk_fresh = fresh_end.generate_chunk(0, 0).expect("fresh end (0,0)");
        let terrain_only = end
            .generate_terrain_chunk(0, 0, None)
            .expect("end terrain (0,0)");

        assert_eq!(chunk_a.kind(), DimensionKind::End);
        assert_eq!(chunk_a.min_y(), 0);
        assert_eq!(chunk_a.height(), 256);
        assert!(chunk_a.end_crystal_intents().is_empty());

        let air = default_state(&assets.transforms, "minecraft:air").unwrap();
        let end_stone = default_state(&assets.transforms, "minecraft:end_stone").unwrap();

        let mut end_stone_count = 0usize;
        for s in 0..16usize {
            let sec = chunk_a.block_section(s).expect("end block section");
            assert_eq!(sec, chunk_b.block_section(s).unwrap());
            assert_eq!(sec, chunk_fresh.block_section(s).unwrap());
            assert_eq!(sec, terrain_only.block_section(s).unwrap());
            if s >= 8 {
                assert!(sec.iter().all(|&st| st == air), "end (0,0) y>=128 must be air");
            } else {
                end_stone_count += sec.iter().filter(|&&st| st == end_stone).count();
            }
            let bio = chunk_a.biome_section(s).expect("end biome section");
            assert!(bio.iter().all(|b| b == "minecraft:the_end"));
        }
        assert!(
            end_stone_count > 1000,
            "central End island chunk (0,0) must have substantial end_stone, got {end_stone_count}"
        );

        let col = end.base_column(0, 0).expect("end base_column");
        assert_eq!(col.len(), 256);
        assert!(col[128..256].iter().all(|&s| s == air));

        // Outer-island erosion routing: verify EndIslandSampler agrees with EndGenerator::sample_biome
        // and exercises all 4 outer biome thresholds (>0.25, >=-0.0625, >=-0.21875, <-0.21875).
        let island_sampler = EndIslandSampler::new(12345).expect("EndIslandSampler(12345)");
        assert_eq!(island_sampler.biome(0, 0).unwrap(), "minecraft:the_end");
        assert_eq!(island_sampler.biome(256, 0).unwrap(), "minecraft:the_end");

        let mut outer_biomes = BTreeMap::<&'static str, (i32, i32)>::new();
        for cx in 65..=145 {
            for cz in (-20..=20).step_by(4) {
                let qx = cx * 4;
                let qz = cz * 4;
                let from_sampler = island_sampler.biome(qx, qz).expect("sampler biome");
                let from_generator = end.sample_biome(qx, 16, qz).expect("generator biome");
                assert_eq!(
                    from_sampler, from_generator,
                    "EndIslandSampler and EndGenerator disagreed at chunk ({cx},{cz})"
                );
                let e = island_sampler.erosion(cx * 16 + 8, cz * 16 + 8);
                let expected = if e > 0.25 {
                    "minecraft:end_highlands"
                } else if e >= -0.0625 {
                    "minecraft:end_midlands"
                } else if e < -0.21875 {
                    "minecraft:small_end_islands"
                } else {
                    "minecraft:end_barrens"
                };
                assert_eq!(from_generator, expected);
                outer_biomes.entry(from_generator).or_insert((cx, cz));
                if outer_biomes.len() == 4 {
                    break;
                }
            }
            if outer_biomes.len() == 4 {
                break;
            }
        }
        for required in [
            "minecraft:end_highlands",
            "minecraft:end_midlands",
            "minecraft:end_barrens",
            "minecraft:small_end_islands",
        ] {
            assert!(
                outer_biomes.contains_key(required),
                "expected outer End biome {required}, found {outer_biomes:?}"
            );
        }

        // Generate an outer end_highlands chunk and verify end_stone + outer biome + 0 spike crystals.
        let (hx, hz) = outer_biomes["minecraft:end_highlands"];
        let outer_chunk = end
            .generate_chunk(hx, hz)
            .expect("outer end_highlands chunk");
        assert!(outer_chunk.end_crystal_intents().is_empty());
        let outer_stone: usize = (0..8usize)
            .map(|s| {
                outer_chunk
                    .block_section(s)
                    .unwrap()
                    .iter()
                    .filter(|&&st| st == end_stone)
                    .count()
            })
            .sum();
        assert!(
            outer_stone > 100,
            "outer end_highlands chunk ({hx},{hz}) must contain end_stone, got {outer_stone}"
        );
        assert!(outer_chunk
            .biome_section(4)
            .unwrap()
            .iter()
            .all(|b| b == "minecraft:end_highlands"));
    }

    #[test]
    fn wg43_end_spikes_and_podium_placement_and_dragon_fight_selection() {
        let assets = pinned_assets();
        let obsidian = default_state(&assets.transforms, "minecraft:obsidian").unwrap();
        let air = default_state(&assets.transforms, "minecraft:air").unwrap();
        let bedrock = default_state(&assets.transforms, "minecraft:bedrock").unwrap();
        let end_stone = default_state(&assets.transforms, "minecraft:end_stone").unwrap();
        let end_portal = default_state(&assets.transforms, "minecraft:end_portal").unwrap();

        // 1. Validate 10 spikes across multiple seeds (radius 42, heights 76+3v, guarded v=1|2).
        for seed in [12345i64, 0, -42] {
            let spikes = end_spikes(seed).expect("end_spikes");
            assert_eq!(spikes.len(), 10);
            let mut heights = BTreeSet::new();
            let mut guarded_heights = BTreeSet::new();
            for (i, s) in spikes.iter().enumerate() {
                let angle = 2.0 * (-std::f64::consts::PI + 0.3141592653589793 * i as f64);
                assert_eq!(s.center_x, (42.0 * angle.cos()).floor() as i32);
                assert_eq!(s.center_z, (42.0 * angle.sin()).floor() as i32);
                assert!((s.height - 76) % 3 == 0);
                let v = (s.height - 76) / 3;
                assert!((0..10).contains(&v));
                assert_eq!(s.radius, 2 + v / 3);
                assert_eq!(s.guarded, v == 1 || v == 2);
                assert!(heights.insert(s.height));
                if s.guarded {
                    assert!(guarded_heights.insert(s.height));
                }
            }
            assert_eq!(heights.len(), 10);
            assert_eq!(guarded_heights, BTreeSet::from([79, 82]));
        }

        // 2. Plan a guarded spike across all overlapping chunks and inspect pillar + iron bars cage + crystal.
        let spikes = end_spikes(12345).unwrap();
        let guarded_spike = spikes
            .iter()
            .copied()
            .find(|s| s.guarded)
            .expect("must have guarded spike");
        let spike_chunks = chunks_for_bounds(
            guarded_spike.center_x - guarded_spike.radius - 2,
            guarded_spike.center_x + guarded_spike.radius + 2,
            guarded_spike.center_z - guarded_spike.radius - 2,
            guarded_spike.center_z + guarded_spike.radius + 2,
        );
        let mut spike_blocks = BTreeMap::<[i32; 3], u32>::new();
        let mut crystals = Vec::new();
        for (cx, cz) in spike_chunks {
            let clip = ChunkClip::new(cx, cz, END_DIMENSION_MIN_Y, END_DIMENSION_HEIGHT).unwrap();
            let plan = plan_spike_chunk(assets, 12345, clip).expect("plan_spike_chunk");
            for w in plan.blocks {
                assert_eq!(w.operation, BlockPlanOperation::Set);
                spike_blocks.insert(w.position, w.state);
            }
            crystals.extend(plan.crystals);
        }
        // Pillar center is obsidian from y=0..height.
        for y in 0..guarded_spike.height {
            assert_eq!(
                spike_blocks.get(&[guarded_spike.center_x, y, guarded_spike.center_z]),
                Some(&obsidian)
            );
        }
        // Guarded iron_bars cage corner (-2, height, -2) connects south & east only; roof center connects all 4.
        let corner_pos = [
            guarded_spike.center_x - 2,
            guarded_spike.height,
            guarded_spike.center_z - 2,
        ];
        let corner_state = *spike_blocks
            .get(&corner_pos)
            .expect("guarded cage corner must be placed");
        assert_eq!(block_name(assets, corner_state), "minecraft:iron_bars");
        assert_eq!(block_prop(assets, corner_state, "north"), "false");
        assert_eq!(block_prop(assets, corner_state, "south"), "true");
        assert_eq!(block_prop(assets, corner_state, "west"), "false");
        assert_eq!(block_prop(assets, corner_state, "east"), "true");

        let roof_pos = [
            guarded_spike.center_x,
            guarded_spike.height + 3,
            guarded_spike.center_z,
        ];
        let roof_state = *spike_blocks
            .get(&roof_pos)
            .expect("guarded cage roof center must be placed");
        assert_eq!(block_name(assets, roof_state), "minecraft:iron_bars");
        for dir in ["north", "south", "west", "east"] {
            assert_eq!(block_prop(assets, roof_state, dir), "true");
        }
        let matching_crystal = crystals
            .iter()
            .find(|c| {
                c.pedestal == [
                    guarded_spike.center_x,
                    guarded_spike.height,
                    guarded_spike.center_z,
                ]
            })
            .expect("guarded spike must emit crystal placement");
        assert_eq!(
            matching_crystal.position,
            [
                f64::from(guarded_spike.center_x) + 0.5,
                f64::from(guarded_spike.height + 1),
                f64::from(guarded_spike.center_z) + 0.5,
            ]
        );

        // 3. EndGenerator::generate_chunk integrates spike obsidian + iron bars + crystal intent.
        let end = end_seed_12345();
        let scx = guarded_spike.center_x.div_euclid(16);
        let scz = guarded_spike.center_z.div_euclid(16);
        let spike_chunk = end
            .generate_chunk(scx, scz)
            .expect("end spike chunk generation");
        assert_eq!(
            spike_chunk
                .block([
                    guarded_spike.center_x,
                    guarded_spike.height - 1,
                    guarded_spike.center_z,
                ])
                .unwrap(),
            obsidian
        );
        assert!(spike_chunk.end_crystal_intents().iter().any(|c| {
            c.pedestal == [
                guarded_spike.center_x,
                guarded_spike.height,
                guarded_spike.center_z,
            ]
        }));

        // Invalid vertical clip fails closed.
        let bad_clip = ChunkClip::new(0, 0, -64, 320).unwrap();
        assert!(plan_spike_chunk(assets, 12345, bad_clip).is_err());

        // 4. EndPodium inactive & active placement across all 4 origin-adjacent chunks (-1..=0, -1..=0).
        let mut inactive_map = BTreeMap::<[i32; 3], BlockPlacement>::new();
        let mut active_map = BTreeMap::<[i32; 3], BlockPlacement>::new();
        for (cx, cz) in [(-1, -1), (-1, 0), (0, -1), (0, 0)] {
            let clip = ChunkClip::new(cx, cz, END_DIMENSION_MIN_Y, END_DIMENSION_HEIGHT).unwrap();
            for w in plan_end_podium(assets, 64, false, clip).expect("inactive podium") {
                assert_eq!(w.operation, BlockPlanOperation::Set);
                inactive_map.insert(w.position, w);
            }
            for w in plan_end_podium(assets, 64, true, clip).expect("active podium") {
                active_map.insert(w.position, w);
            }
        }
        for y in 64..68 {
            assert_eq!(inactive_map[&[0, y, 0]].state, bedrock);
            assert_eq!(active_map[&[0, y, 0]].state, bedrock);
        }
        for (dx, dz, dir) in [
            (0, -1, "north"),
            (1, 0, "east"),
            (0, 1, "south"),
            (-1, 0, "west"),
        ] {
            let st = inactive_map[&[dx, 66, dz]].state;
            assert_eq!(block_name(assets, st), "minecraft:wall_torch");
            assert_eq!(block_prop(assets, st, "facing"), dir);
        }
        // Floor y=63: inner bedrock, outer rim end_stone.
        assert_eq!(inactive_map[&[0, 63, 0]].state, bedrock);
        assert_eq!(inactive_map[&[3, 63, 0]].state, end_stone);
        // Basin y=64 at (1, 64, 0): inactive -> air (Set), active -> end_portal (DropPreviousIfDifferentThenSet).
        assert_eq!(inactive_map[&[1, 64, 0]].state, air);
        assert_eq!(inactive_map[&[1, 64, 0]].operation, BlockPlanOperation::Set);
        assert_eq!(active_map[&[1, 64, 0]].state, end_portal);
        assert_eq!(
            active_map[&[1, 64, 0]].operation,
            BlockPlanOperation::DropPreviousIfDifferentThenSet
        );

        // apply_static_block_plan accepts inactive podium (all Set) and rejects active podium drop-ops.
        let mut chunk00 = end.generate_chunk(0, 0).expect("end (0,0)");
        let clip00 = ChunkClip::new(0, 0, END_DIMENSION_MIN_Y, END_DIMENSION_HEIGHT).unwrap();
        let inactive00 = plan_end_podium(assets, 64, false, clip00).unwrap();
        let active00 = plan_end_podium(assets, 64, true, clip00).unwrap();
        assert!(chunk00.apply_static_block_plan(assets, &active00).is_err());
        chunk00
            .apply_static_block_plan(assets, &inactive00)
            .expect("inactive podium static plan applies cleanly");
        assert_eq!(chunk00.block([0, 67, 0]).unwrap(), bedrock);

        // 5. EndFightPodium::select + EndGenerator::project_fight_podium.
        let saved = EndFightPodium::select(
            assets,
            Some([0, 72, 0]),
            0,
            0,
            true,
            |_, _| unreachable!("saved podium must not query heightmap"),
            |_| unreachable!("saved podium must not query terrain"),
        )
        .expect("saved fight podium");
        assert_eq!(saved.position, [0, 72, 0]);
        assert!(saved.active);

        let projected = end
            .project_fight_podium(0, 0, saved)
            .expect("project_fight_podium");
        let direct = plan_end_podium_at(assets, [0, 72, 0], true, clip00).unwrap();
        assert_eq!(projected.len(), direct.len());

        // Unsaved selection descends through existing bedrock above y=63 and clamps low height to y=1.
        let descended = EndFightPodium::select(
            assets,
            None,
            0,
            0,
            false,
            |_, _| Ok(68),
            |p| Ok(if p[1] >= 65 { bedrock } else { end_stone }),
        )
        .expect("unsaved descended podium");
        assert_eq!(descended.position, [0, 64, 0]);

        let clamped = EndFightPodium::select(
            assets,
            None,
            0,
            0,
            false,
            |_, _| Ok(0),
            |_| Ok(air),
        )
        .expect("clamped podium");
        assert_eq!(clamped.position, [0, 1, 0]);

        assert!(
            EndFightPodium::select(assets, Some([0, 0, 0]), 0, 0, false, |_, _| Ok(64), |_| Ok(air))
                .is_err()
        );
        assert!(EndFightPodium::select(
            assets,
            Some([0, 253, 0]),
            0,
            0,
            false,
            |_, _| Ok(64),
            |_| Ok(air)
        )
        .is_err());
    }

    #[test]
    fn wg43_world_spawn_finder_and_initial_mob_spawner() {
        let assets = pinned_assets();
        let overworld_settings = assets
            .noise_settings
            .get("minecraft:overworld")
            .expect("official overworld noise settings");
        let end_cfg = end_settings(assets).unwrap();
        let nether_cfg = nether_settings(assets).unwrap();

        // 1. NoiseSpawnFinder against real Overworld CompiledDensityGraph + official spawn_target.
        let ow_graph = CompiledDensityGraph::compile_overworld(assets, 12345)
            .expect("overworld compiled density graph");
        let mut cursor = ow_graph.cursor();
        let real_suggestion = WorldSpawnFinder::noise_suggestion(overworld_settings, |name, x, y, z| {
            if let Ok(v) = cursor.named(name, x, y, z) {
                Ok(v)
            } else {
                let key = name.strip_prefix("minecraft:").unwrap_or(name);
                Ok(cursor.router(key, x, y, z)?)
            }
        })
        .expect("real overworld NoiseSpawnFinder must succeed");
        let mut cursor2 = ow_graph.cursor();
        let real_suggestion_repeat =
            WorldSpawnFinder::noise_suggestion(overworld_settings, |name, x, y, z| {
                if let Ok(v) = cursor2.named(name, x, y, z) {
                    Ok(v)
                } else {
                    let key = name.strip_prefix("minecraft:").unwrap_or(name);
                    Ok(cursor2.router(key, x, y, z)?)
                }
            })
            .expect("repeat real overworld NoiseSpawnFinder");
        assert_eq!(real_suggestion, real_suggestion_repeat);
        assert!(real_suggestion.fitness >= 0);
        assert!(real_suggestion.x.abs() <= 2560 && real_suggestion.z.abs() <= 2560);

        // Analytic pocket test verifies spiral finds zero-distance climate pocket, plus fail-closed guards.
        let analytic = WorldSpawnFinder::noise_suggestion(overworld_settings, |_name, x, _y, z| {
            let dx = f64::from(x - 128);
            let dz = f64::from(z + 96);
            let dist = (dx * dx + dz * dz).sqrt();
            Ok(if dist <= 40.0 { 0.0 } else { 5.0 })
        })
        .expect("analytic NoiseSpawnFinder");
        assert!(
            (analytic.x - 128).abs() <= 40 && (analytic.z + 96).abs() <= 40,
            "expected spawn suggestion near (128,-96), got {analytic:?}"
        );
        assert!(
            WorldSpawnFinder::noise_suggestion(overworld_settings, |_, _, _, _| Ok(f32::NAN))
                .is_err()
        );
        // Nether/End have empty spawn_target -> fail closed.
        assert!(WorldSpawnFinder::noise_suggestion(nether_cfg, |_, _, _, _| Ok(0.0)).is_err());
        assert!(WorldSpawnFinder::noise_suggestion(end_cfg, |_, _, _, _| Ok(0.0)).is_err());

        // 2. WorldSpawnFinder::find_spawn 11x11 chunk spiral order + fluid/surface/ceiling/none guards.
        let mut visited_chunks = Vec::new();
        let mut seen_chunks = BTreeSet::new();
        let no_spawn = WorldSpawnFinder::find_spawn(
            NoiseSpawnSuggestion {
                x: 0,
                z: 0,
                fitness: 0,
            },
            |bx, bz| {
                let c = (bx.div_euclid(16), bz.div_euclid(16));
                if seen_chunks.insert(c) {
                    visited_chunks.push(c);
                }
                Ok(SpawnColumn {
                    min_y: -64,
                    max_y_exclusive: 320,
                    motion_blocking: 62,
                    world_surface: 62,
                    ocean_floor: 40, // water-covered -> skipped
                    ceiling_generator_spawn_height: None,
                })
            },
            |_, _, _| unreachable!("water-covered column must be skipped before block checks"),
        )
        .expect("empty 11x11 search returns Ok(None)");
        assert_eq!(no_spawn, None);
        assert_eq!(visited_chunks.len(), 121, "must visit all 11x11=121 chunks");
        assert_eq!(
            &visited_chunks[..9],
            &[
                (0, 0),
                (1, 0),
                (1, 1),
                (0, 1),
                (-1, 1),
                (-1, 0),
                (-1, -1),
                (0, -1),
                (1, -1),
            ]
        );
        for &(cx, cz) in &visited_chunks {
            assert!((-5..=5).contains(&cx) && (-5..=5).contains(&cz));
        }

        // Finds first full upward collision face scanning downward, skipping fluid-blocked column (0,0).
        let found = WorldSpawnFinder::find_spawn(
            NoiseSpawnSuggestion {
                x: 0,
                z: 0,
                fitness: 0,
            },
            |_bx, _bz| {
                Ok(SpawnColumn {
                    min_y: -64,
                    max_y_exclusive: 320,
                    motion_blocking: 70,
                    world_surface: 70,
                    ocean_floor: 70,
                    ceiling_generator_spawn_height: Some(68),
                })
            },
            |bx, y, bz| {
                if bx == 0 && bz == 0 {
                    // Fluid at top breaks scan for column (0,0).
                    Ok(SpawnBlockGeometry {
                        fluid_empty: false,
                        full_upward_collision_face: false,
                    })
                } else {
                    Ok(SpawnBlockGeometry {
                        fluid_empty: true,
                        full_upward_collision_face: y == 67,
                    })
                }
            },
        )
        .expect("valid spawn column must be found");
        assert_eq!(found, Some([0, 68, 1]));

        // 3. InitialMobSpawner against real MC 26.3 biome creature tables.
        assert!(
            arrow_protocol::generated::REPORTS_REGISTRIES_LOADED,
            "InitialMobSpawner::creature_table requires official MC 26.3 entity_type registry \
             (run in main repo with generated/reports/ or set ARROW_REPORTS_DIR=<main-repo>/generated/reports)"
        );
        let plains_table = InitialMobSpawner::creature_table(assets, "minecraft:plains")
            .expect("plains creature table");
        assert!(plains_table.probability > 0.0 && plains_table.probability < 1.0);
        assert!(
            !plains_table.entries.is_empty(),
            "minecraft:plains must have natural creature spawns"
        );
        let plains_entities: BTreeSet<&str> = plains_table
            .entries
            .iter()
            .map(|e| e.entity.as_str())
            .collect();
        assert!(plains_entities.contains("minecraft:sheep"));
        assert!(plains_entities.contains("minecraft:cow"));
        assert!(plains_entities.contains("minecraft:pig"));

        let end_table = InitialMobSpawner::creature_table(assets, "minecraft:the_end")
            .expect("the_end creature table");
        assert!(end_table.entries.is_empty());
        assert!(InitialMobSpawner::creature_table(assets, "minecraft:nonexistent_biome").is_err());

        // Disabled by dimension settings (End) or spawn_mobs=false.
        assert!(
            InitialMobSpawner::first_group(assets, end_cfg, 12345, 0, 0, "minecraft:plains", true)
                .unwrap()
                .is_none()
        );
        assert!(InitialMobSpawner::first_group(
            assets,
            overworld_settings,
            12345,
            0,
            0,
            "minecraft:plains",
            false
        )
        .unwrap()
        .is_none());

        // Scan 64 plains chunks to verify both Some(FirstCreatureGroup) and None outcomes + determinism.
        let mut spawned = Vec::new();
        let mut skipped = 0usize;
        for cx in 0..64 {
            let group = InitialMobSpawner::first_group(
                assets,
                overworld_settings,
                12345,
                cx,
                0,
                "minecraft:plains",
                true,
            )
            .expect("first_group plains");
            if let Some(g) = group {
                let entry = plains_table
                    .entries
                    .iter()
                    .find(|e| e.entity == g.entity)
                    .expect("spawned creature must belong to plains table");
                assert!((entry.min_count..=entry.max_count).contains(&g.count));
                assert!((cx * 16..cx * 16 + 16).contains(&g.origin_x));
                assert!((0..16).contains(&g.origin_z));
                // Determinism check on first spawned chunk.
                if spawned.is_empty() {
                    let repeat = InitialMobSpawner::first_group(
                        assets,
                        overworld_settings,
                        12345,
                        cx,
                        0,
                        "minecraft:plains",
                        true,
                    )
                    .unwrap()
                    .expect("deterministic repeat");
                    assert_eq!(g.entity, repeat.entity);
                    assert_eq!(g.count, repeat.count);
                    assert_eq!(g.origin_x, repeat.origin_x);
                    assert_eq!(g.origin_z, repeat.origin_z);
                }
                spawned.push(g);
            } else {
                skipped += 1;
            }
        }
        assert!(!spawned.is_empty(), "expected at least one plains creature group");
        assert!(skipped > 0, "expected probability gate to skip most chunks");
    }

    #[test]
    fn wg43_buried_treasure_igloo_and_shipwreck_structures() {
        let assets = pinned_assets();
        let air = default_state(&assets.transforms, "minecraft:air").unwrap();
        let sand = default_state(&assets.transforms, "minecraft:sand").unwrap();
        let water = default_state(&assets.transforms, "minecraft:water").unwrap();
        let stone = default_state(&assets.transforms, "minecraft:stone").unwrap();

        // --- Structure 1: minecraft:buried_treasure ---
        let clip00 = ChunkClip::new(0, 0, -64, 320).unwrap();
        for support_name in [
            "minecraft:sandstone",
            "minecraft:stone",
            "minecraft:andesite",
            "minecraft:granite",
            "minecraft:diorite",
        ] {
            let support_id = default_state(&assets.transforms, support_name).unwrap();
            let plan = plan_buried_treasure(assets, clip00, 62, |p| {
                if p == [9, 58, 9] {
                    Ok(StructureTerrainBlock {
                        state: support_id,
                        solid_render: true,
                    })
                } else if p == [9, 59, 8] {
                    // Single solid north neighbor -> chest must face away (south).
                    Ok(StructureTerrainBlock {
                        state: stone,
                        solid_render: true,
                    })
                } else if p[1] == 59 {
                    Ok(StructureTerrainBlock {
                        state: water,
                        solid_render: false,
                    })
                } else if p[1] <= 58 {
                    Ok(StructureTerrainBlock {
                        state: sand,
                        solid_render: true,
                    })
                } else {
                    Ok(StructureTerrainBlock {
                        state: air,
                        solid_render: false,
                    })
                }
            })
            .expect("buried treasure plan")
            .expect("must locate support block");
            let chest = plan.chest.expect("must plan buried treasure chest");
            assert_eq!(chest.position, [9, 59, 9]);
            assert_eq!(block_name(assets, chest.state), "minecraft:chest");
            // Adjacent water neighbors are filled with sand (solid_render=true) before reorientation,
            // so all 4 horizontal sides are solid -> north->south->west->east.
            assert_eq!(block_prop(assets, chest.state, "facing"), "east");
            assert!(!plan.fills.is_empty());

            // Stamp created chest NBT (nonzero seed + zero seed omission + negative guards).
            let mut chest_nbt = new_be_nbt("minecraft:chest", chest.position);
            chest
                .stamp_created_chest(&mut chest_nbt, || 424242)
                .expect("stamp buried treasure chest");
            assert_eq!(
                chest_nbt.get_str("LootTable"),
                Some(BuriedTreasureChest::LOOT_TABLE)
            );
            assert_eq!(chest_nbt.get_long("LootTableSeed"), Some(424242));
            // Re-stamping fails closed.
            assert!(chest.stamp_created_chest(&mut chest_nbt, || 1).is_err());

            let mut zero_nbt = new_be_nbt("minecraft:chest", chest.position);
            chest
                .stamp_created_chest(&mut zero_nbt, || 0)
                .expect("stamp with zero seed");
            assert!(zero_nbt.get("LootTableSeed").is_none());
        }
        // Single solid-render neighbor (north) with non-liquid non-solid_render glass on other 3 sides -> faces south.
        let glass = default_state(&assets.transforms, "minecraft:glass").unwrap();
        let sandstone_id = default_state(&assets.transforms, "minecraft:sandstone").unwrap();
        let single_solid = plan_buried_treasure(assets, clip00, 62, |p| {
            if p == [9, 58, 9] {
                Ok(StructureTerrainBlock {
                    state: sandstone_id,
                    solid_render: true,
                })
            } else if p == [9, 59, 8] {
                Ok(StructureTerrainBlock {
                    state: stone,
                    solid_render: true,
                })
            } else {
                Ok(StructureTerrainBlock {
                    state: glass,
                    solid_render: false,
                })
            }
        })
        .expect("single-solid buried treasure")
        .expect("must locate sandstone support");
        let single_chest = single_solid.chest.expect("chest expected");
        assert_eq!(block_prop(assets, single_chest.state, "facing"), "south");

        // Existing chest at anchor returns chest: None.
        let chest_default = default_state(&assets.transforms, "minecraft:chest").unwrap();
        let existing_chest = plan_buried_treasure(assets, clip00, 62, |p| {
            if p == [9, 58, 9] {
                Ok(StructureTerrainBlock {
                    state: sandstone_id,
                    solid_render: true,
                })
            } else if p == [9, 59, 9] {
                Ok(StructureTerrainBlock {
                    state: chest_default,
                    solid_render: false,
                })
            } else {
                Ok(StructureTerrainBlock {
                    state: sand,
                    solid_render: true,
                })
            }
        })
        .expect("existing-chest scan")
        .expect("must locate support");
        assert!(existing_chest.chest.is_none());
        // No valid support block returns Ok(None).
        let no_support = plan_buried_treasure(assets, clip00, 62, |_| {
            Ok(StructureTerrainBlock {
                state: sand,
                solid_render: true,
            })
        })
        .expect("no-support scan");
        assert!(no_support.is_none());

        // --- Structure 2: minecraft:igloo ---
        let mut igloo_plain = None;
        let mut igloo_basement = None;
        for cx in 0..64 {
            let start = IglooStart::selected_start(assets, 12345, cx, 0).expect("igloo start");
            if start.basement_units().is_none() && igloo_plain.is_none() {
                igloo_plain = Some(start);
            } else if start.basement_units().is_some() && igloo_basement.is_none() {
                igloo_basement = Some(start);
            }
            if igloo_plain.is_some() && igloo_basement.is_some() {
                break;
            }
        }
        let plain = igloo_plain.expect("must find no-basement igloo");
        let plain_pieces = plain
            .adjust_pieces(assets, |map, _, _| {
                assert_eq!(map, StructureHeightmap::WorldSurfaceWg);
                Ok(70)
            })
            .expect("plain igloo pieces");
        assert_eq!(plain_pieces.len(), 1);
        assert_eq!(plain_pieces[0].template, "minecraft:igloo/top");

        let with_basement = igloo_basement.expect("must find basement igloo");
        let units = with_basement.basement_units().unwrap();
        assert!((4..=11).contains(&units));
        let basement_pieces = with_basement
            .adjust_pieces(assets, |_, _, _| Ok(72))
            .expect("basement igloo pieces");
        assert_eq!(basement_pieces.len(), (units + 1) as usize);
        assert_eq!(basement_pieces[0].template, "minecraft:igloo/bottom");
        assert_eq!(
            basement_pieces.last().unwrap().template,
            "minecraft:igloo/top"
        );

        let mut igloo_blocks = 0usize;
        let mut igloo_entities = 0usize;
        let mut igloo_snow_caps = 0usize;
        let mut igloo_loot = Vec::new();
        let mut igloo_marker_writes = 0usize;
        for piece in basement_pieces {
            for (cx, cz) in piece_covering_chunks(assets, &piece) {
                let clip = ChunkClip::new(cx, cz, -64, 320).unwrap();
                let projected = plan_igloo_piece_chunk(assets, piece.clone(), clip)
                    .expect("plan_igloo_piece_chunk");
                igloo_blocks += projected.blocks.len();
                igloo_entities += projected.entities.len();
                if let Some(cap) = projected.snow_cap {
                    assert_eq!(block_name(assets, cap.snow_state), "minecraft:snow_block");
                    assert_eq!(cap.below, [cap.position[0], cap.position[1] - 1, cap.position[2]]);
                    igloo_snow_caps += 1;
                }
                igloo_marker_writes += projected.marker_writes.len();
                igloo_loot.extend(projected.loot);
            }
        }
        assert!(igloo_blocks > 200, "igloo must project real template blocks");
        assert_eq!(igloo_snow_caps, 1, "igloo/top must emit one ConditionalSnowCap");
        assert_eq!(igloo_loot.len(), 1, "igloo/bottom must emit chest loot marker");
        assert_eq!(igloo_loot[0].loot_table, "minecraft:chests/igloo_chest");
        assert_eq!(igloo_marker_writes, 1);
        assert!(
            igloo_entities >= 2,
            "igloo/bottom template must project villager + zombie_villager entities, got {igloo_entities}"
        );
        let mut igloo_chest_nbt = new_be_nbt("minecraft:chest", igloo_loot[0].position);
        igloo_loot[0]
            .stamp_created_chest(&mut igloo_chest_nbt, || 777)
            .expect("stamp igloo chest");
        assert_eq!(
            igloo_chest_nbt.get_str("LootTable"),
            Some("minecraft:chests/igloo_chest")
        );

        // --- Structures 3 & 4: minecraft:shipwreck & minecraft:shipwreck_beached ---
        for name in SHIPWRECK_BEACHED {
            let id = format!("minecraft:shipwreck/{name}");
            assert!(assets.templates.contains_key(&id), "missing template {id}");
        }
        for name in SHIPWRECK_OCEAN {
            let id = format!("minecraft:shipwreck/{name}");
            assert!(assets.templates.contains_key(&id), "missing template {id}");
        }

        for beached in [false, true] {
            let mut found_loot = false;
            let mut total_blocks = 0usize;
            for cx in 0..24 {
                let start = ShipwreckStart::selected_start(assets, 12345, cx, 0, beached)
                    .expect("shipwreck start");
                assert!(start.template().starts_with("minecraft:shipwreck/"));
                let piece = start
                    .adjust_piece(
                        assets,
                        |map, _, _| {
                            let expected = if beached {
                                StructureHeightmap::WorldSurfaceWg
                            } else {
                                StructureHeightmap::OceanFloorWg
                            };
                            assert_eq!(map, expected);
                            Ok(if beached { 65 } else { 42 })
                        },
                        || Ok(1),
                    )
                    .expect("shipwreck adjust_piece");
                for (pcx, pcz) in piece_covering_chunks(assets, &piece) {
                    let clip = ChunkClip::new(pcx, pcz, -64, 320).unwrap();
                    let proj = plan_shipwreck_piece_chunk(assets, piece.clone(), clip)
                        .expect("plan_shipwreck_piece_chunk");
                    for b in &proj.blocks {
                        let bname = block_name(assets, b.state);
                        assert_ne!(bname, "minecraft:air");
                        assert_ne!(bname, "minecraft:structure_block");
                    }
                    total_blocks += proj.blocks.len();
                    for loot in &proj.loot {
                        assert!(matches!(
                            loot.loot_table,
                            "minecraft:chests/shipwreck_map"
                                | "minecraft:chests/shipwreck_treasure"
                                | "minecraft:chests/shipwreck_supply"
                        ));
                        found_loot = true;
                    }
                }
                if found_loot && total_blocks > 200 {
                    break;
                }
            }
            assert!(total_blocks > 200, "shipwreck beached={beached} must place blocks");
            assert!(found_loot, "shipwreck beached={beached} must emit chest loot markers");
        }
        // Negative guard: beached stagger >= 3 fails closed.
        let beached_start =
            ShipwreckStart::selected_start(assets, 12345, 0, 0, true).expect("beached start");
        assert!(beached_start
            .adjust_piece(assets, |_, _, _| Ok(65), || Ok(3))
            .is_err());
    }

    #[test]
    fn wg43_ocean_ruin_cold_and_warm_with_global_five_block_cap() {
        let assets = pinned_assets();

        // --- Structures 5 & 6: minecraft:ocean_ruin_cold & minecraft:ocean_ruin_warm ---
        for temp in [OceanRuinTemperature::Warm, OceanRuinTemperature::Cold] {
            let (expected_suspicious, expected_arch_loot) = match temp {
                OceanRuinTemperature::Warm => (
                    "minecraft:suspicious_sand",
                    "minecraft:archaeology/ocean_ruin_warm",
                ),
                OceanRuinTemperature::Cold => (
                    "minecraft:suspicious_gravel",
                    "minecraft:archaeology/ocean_ruin_cold",
                ),
            };

            let mut saw_cluster = false;
            let mut verified_five_cap_cross_chunk = false;
            let mut saw_chest = false;
            let mut saw_drowned = false;

            for cx in 0..80 {
                let start = OceanRuinStart::selected_start(assets, 12345, cx, 0, temp)
                    .expect("ocean ruin start");
                assert!(!start.pieces.is_empty());
                let min_cluster_len = match temp {
                    OceanRuinTemperature::Warm => 2,
                    OceanRuinTemperature::Cold => 4,
                };
                if start.pieces.len() >= min_cluster_len {
                    saw_cluster = true;
                }

                // Shift the first piece across a chunk boundary to stress the global 5-block cap!
                let primary = &start.pieces[0];
                let adjusted_flat = primary
                    .adjust(
                        assets,
                        -64,
                        |map, _, _| {
                            assert_eq!(map, StructureHeightmap::OceanFloorWg);
                            Ok(48)
                        },
                        |_| {
                            Ok(OceanRuinTerrain {
                                air: false,
                                fluid_water: false,
                                ice_tag: false,
                            })
                        },
                    )
                    .expect("ocean ruin adjust flat");
                assert_eq!(adjusted_flat.piece.transform.origin[1], 48);

                // Exercise deep slope lowering on the first chunk.
                if cx == 0 {
                    let adjusted_slope = primary
                        .adjust(
                            assets,
                            -64,
                            |_, _, _| Ok(48),
                            |p| {
                                Ok(OceanRuinTerrain {
                                    air: false,
                                    fluid_water: p[1] > 40,
                                    ice_tag: false,
                                })
                            },
                        )
                        .expect("ocean ruin adjust slope");
                    assert_eq!(adjusted_slope.piece.transform.origin[1], 41);
                }

                // Move origin X so the piece deliberately straddles two chunks (x % 16 == 13).
                let mut straddling = adjusted_flat.clone();
                let base_chunk_x = straddling.piece.transform.origin[0].div_euclid(16);
                straddling.piece.transform.origin[0] = base_chunk_x * 16 + 13;
                let covering = piece_covering_chunks(assets, &straddling.piece);

                let mut total_suspicious_across_chunks = 0usize;
                let mut expected_whole_count: Option<usize> = None;
                for (pcx, pcz) in &covering {
                    let clip = ChunkClip::new(*pcx, *pcz, -64, 320).unwrap();
                    let plan = plan_ocean_ruin_piece_chunk(assets, 12345, &straddling, clip, 63)
                        .expect("plan_ocean_ruin_piece_chunk");
                    assert!(
                        plan.whole_piece_suspicious_count <= 5,
                        "global archaeology cap must never exceed 5"
                    );
                    if let Some(prev) = expected_whole_count {
                        assert_eq!(
                            prev, plan.whole_piece_suspicious_count,
                            "whole_piece_suspicious_count must be identical across all chunk clips"
                        );
                    } else {
                        expected_whole_count = Some(plan.whole_piece_suspicious_count);
                    }
                    for b in &plan.blocks {
                        if block_name(assets, b.state) == expected_suspicious {
                            let nbt = b
                                .nbt
                                .as_ref()
                                .expect("suspicious block must carry archaeology NBT");
                            assert_eq!(nbt.get_str("LootTable"), Some(expected_arch_loot));
                            assert!(nbt.get_long("LootTableSeed").is_some());
                            total_suspicious_across_chunks += 1;
                        }
                    }
                    for chest in &plan.chests {
                        let expected_loot = if straddling.large {
                            "minecraft:chests/underwater_ruin_big"
                        } else {
                            "minecraft:chests/underwater_ruin_small"
                        };
                        assert_eq!(chest.loot.loot_table, expected_loot);
                        let wet = chest.state(assets, true).expect("waterlogged chest");
                        let dry = chest.state(assets, false).expect("dry chest");
                        assert_eq!(block_prop(assets, wet, "waterlogged"), "true");
                        assert_eq!(block_prop(assets, dry, "waterlogged"), "false");
                        saw_chest = true;
                    }
                    for drowned in &plan.drowned {
                        assert!(drowned.persistent);
                        let expected_repl = if drowned.block_position[1] > 63 {
                            "minecraft:air"
                        } else {
                            "minecraft:water"
                        };
                        assert_eq!(
                            block_name(assets, drowned.marker_replacement_after_native_spawn),
                            expected_repl
                        );
                        saw_drowned = true;
                    }
                }
                let whole = expected_whole_count.expect("covering chunks non-empty");
                assert_eq!(
                    total_suspicious_across_chunks, whole,
                    "sum of suspicious blocks across all covering chunks must equal global count"
                );
                if covering.len() >= 2 && whole == 5 {
                    verified_five_cap_cross_chunk = true;
                }
                if saw_cluster && verified_five_cap_cross_chunk && saw_chest && saw_drowned {
                    break;
                }
            }
            assert!(saw_cluster, "expected clustered ocean ruin for {temp:?}");
            assert!(
                verified_five_cap_cross_chunk,
                "expected cross-chunk global 5-block cap hit for {temp:?}"
            );
            assert!(saw_chest, "expected ocean ruin chest marker for {temp:?}");
            assert!(saw_drowned, "expected ocean ruin drowned marker for {temp:?}");
        }
    }

    #[test]
    fn wg43_swamp_hut_and_end_city_structures() {
        let assets = pinned_assets();
        let air = default_state(&assets.transforms, "minecraft:air").unwrap();
        let dirt = default_state(&assets.transforms, "minecraft:dirt").unwrap();

        // --- Structure 7: minecraft:swamp_hut ---
        let hut = SwampHutStart::selected_start(assets, 12345, 0, 0).expect("swamp hut start");
        let mut hut_blocks = BTreeMap::<[i32; 3], u32>::new();
        let mut fence_postprocess = BTreeSet::new();
        let mut hut_entities = Vec::new();
        let mut persisted_ground = None;

        for (cx, cz) in [(0, 0), (1, 0), (0, 1)] {
            let clip = ChunkClip::new(cx, cz, -64, 320).unwrap();
            let maybe = hut
                .plan(
                    assets,
                    clip,
                    SwampHutProgress{previous_ground:persisted_ground,witch_attempted:false,cat_attempted:false},
                    |map, _, _| {
                        assert_eq!(map, StructureHeightmap::MotionBlockingNoLeaves);
                        Ok(65)
                    },
                    |p| {
                        Ok(StructureSupportBlock {
                            state: if p[1] >= 62 { air } else { dirt },
                            liquid: false,
                        })
                    },
                )
                .expect("swamp hut plan");
            if let Some(plan) = maybe {
                assert_eq!(plan.ground_y, 65);
                persisted_ground = Some(plan.ground_y);
                for w in plan.block_writes {
                    hut_blocks.insert(w.position, w.state);
                }
                fence_postprocess.extend(plan.shape_postprocess);
                hut_entities.extend(plan.entities);
            }
        }
        let hut_names: BTreeSet<&str> = hut_blocks
            .values()
            .map(|&s| block_name(assets, s))
            .collect();
        for required in [
            "minecraft:spruce_planks",
            "minecraft:oak_log",
            "minecraft:oak_fence",
            "minecraft:potted_red_mushroom",
            "minecraft:crafting_table",
            "minecraft:cauldron",
            "minecraft:spruce_stairs",
        ] {
            assert!(
                hut_names.contains(required),
                "swamp hut missing expected block {required}"
            );
        }
        assert_eq!(fence_postprocess.len(), 4, "swamp hut must record 4 oak fences");
        // Verify downward oak_log support posts extended down to y=62 (stopping before y=61 dirt).
        let support_logs = hut_blocks
            .iter()
            .filter(|(p, st)| p[1] < 65 && block_name(assets, **st) == "minecraft:oak_log")
            .count();
        assert_eq!(support_logs, 12, "4 posts x 3 air rows (y=64,63,62) = 12 logs");
        assert_eq!(hut_entities.len(), 2);
        assert!(hut_entities
            .iter()
            .any(|e| e.entity == "minecraft:witch" && e.once_flag == "Witch" && e.persistent && !e.black_cat_structure_tag));
        assert!(hut_entities
            .iter()
            .any(|e| e.entity == "minecraft:cat" && e.once_flag == "Cat" && e.persistent && e.black_cat_structure_tag));
        // Attempted flags suppress duplicate entity intents.
        let repeat_plan = hut
            .plan(
                assets,
                ChunkClip::new(0, 0, -64, 320).unwrap(),
                Some(65),
                true,
                true,
                |_, _, _| Ok(65),
                |_| Ok(StructureSupportBlock { state: dirt, liquid: false }),
            )
            .unwrap()
            .unwrap();
        assert!(repeat_plan.entities.is_empty());

        // --- Structure 8: minecraft:end_city ---
        // Negative start guards.
        assert!(EndCityStart::selected_start(assets, 12345, 80, 0, false, |_, _| Ok(64), |_| Ok(true))
            .unwrap()
            .is_none());
        assert!(EndCityStart::selected_start(assets, 12345, 80, 0, true, |_, _| Ok(59), |_| Ok(true))
            .unwrap()
            .is_none());
        assert!(EndCityStart::selected_start(assets, 12345, 80, 0, true, |_, _| Ok(64), |_| Ok(false))
            .unwrap()
            .is_none());

        // Scan seeds/chunks for an End City that includes a ship (for ElytraFrame) + chests + shulkers.
        let mut city_with_ship = None;
        for cx in 80..220 {
            if let Some(city) = EndCityStart::selected_start(
                assets,
                12345,
                cx,
                0,
                true,
                |_, _| Ok(64),
                |_| Ok(true),
            )
            .expect("end city start")
            {
                if city
                    .pieces
                    .iter()
                    .any(|p| p.piece.template == "minecraft:end_city/ship")
                {
                    city_with_ship = Some(city);
                    break;
                }
            }
        }
        let city = city_with_ship.expect("must find End City generating minecraft:end_city/ship");
        assert!(city.pieces.len() > 5);
        assert!(city.tower_attached);

        let mut total_blocks = 0usize;
        let mut chest_loot = 0usize;
        let mut shulkers = 0usize;
        let mut elytra_frames = 0usize;
        for piece_plan in &city.pieces {
            for (pcx, pcz) in piece_covering_chunks(assets, &piece_plan.piece) {
                let clip = ChunkClip::new(pcx, pcz, END_DIMENSION_MIN_Y, END_DIMENSION_HEIGHT)
                    .unwrap();
                let proj = plan_end_city_piece_chunk(assets, piece_plan, clip, |_| Ok(true))
                    .expect("plan_end_city_piece_chunk");
                total_blocks += proj.blocks.len();
                for loot in &proj.loot {
                    assert_eq!(loot.loot_table, "minecraft:chests/end_city_treasure");
                    chest_loot += 1;
                }
                for ent in &proj.entities {
                    match ent {
                        EndCityEntityIntent::Shulker { .. } => shulkers += 1,
                        EndCityEntityIntent::ElytraFrame { facing, .. } => {
                            assert!(matches!(*facing, "north" | "east" | "south" | "west"));
                            elytra_frames += 1;
                        }
                    }
                }
                // spawnable=false suppresses all entity intents cleanly.
                let suppressed =
                    plan_end_city_piece_chunk(assets, piece_plan, clip, |_| Ok(false))
                        .expect("suppressed end city projection");
                assert!(suppressed.entities.is_empty());
            }
        }
        assert!(total_blocks > 500, "end city must place real purpur/brick blocks");
        assert!(chest_loot > 0, "end city must emit end_city_treasure loot");
        assert!(shulkers > 0, "end city must emit Shulker intents");
        assert_eq!(elytra_frames, 1, "end city ship must emit exactly 1 ElytraFrame intent");
    }

    #[test]
    fn wg43_all_seven_ruined_portal_structures_and_processors() {
        let assets = pinned_assets();
        let air = default_state(&assets.transforms, "minecraft:air").unwrap();
        let bedrock = default_state(&assets.transforms, "minecraft:bedrock").unwrap();
        let lava = default_state(&assets.transforms, "minecraft:lava").unwrap();

        // --- Structures 9..15: All 7 pinned ruined_portal variants ---
        let variants = [
            ("minecraft:ruined_portal", -64, 320, false, false),
            ("minecraft:ruined_portal_desert", -64, 320, false, false),
            ("minecraft:ruined_portal_jungle", -64, 320, false, false),
            ("minecraft:ruined_portal_mountain", -64, 320, false, false),
            ("minecraft:ruined_portal_nether", 0, 128, true, false),
            ("minecraft:ruined_portal_ocean", -64, 320, false, true),
            ("minecraft:ruined_portal_swamp", -64, 320, false, false),
        ];

        let mut saw_jigsaw_followup = false;
        let mut saw_aged_or_crying = false;

        for (id, min_y, max_y, expect_blackstone, expect_ocean_floor) in variants {
            let start = RuinedPortalStart::selected_start(
                assets,
                id,
                RuinedPortalSelection{seed:12345,chunk:[4,7],min_y,max_y_exclusive:max_y},
                |_map, _, _| Ok(68),
                |_map, p| Ok(p[1] <= 66),
                |_| Ok(true),
                |_| Ok(id == "minecraft:ruined_portal_mountain"),
            )
            .expect("ruined portal start")
            .expect("valid biome must yield RuinedPortalStart");

            assert!(start.piece.template.starts_with("minecraft:ruined_portal/"));
            assert_eq!(start.properties.replace_with_blackstone, expect_blackstone);
            if expect_ocean_floor {
                assert_eq!(start.placement, PortalVerticalPlacement::OnOceanFloor);
            }
            if id == "minecraft:ruined_portal_nether" {
                assert_eq!(start.placement, PortalVerticalPlacement::InNether);
            }
            if id == "minecraft:ruined_portal_desert" {
                assert_eq!(start.placement, PortalVerticalPlacement::PartlyBuried);
            }
            if id == "minecraft:ruined_portal_jungle" {
                assert!(start.properties.mossiness > 0.0);
                assert!(start.properties.vines);
                assert!(start.properties.overgrown);
            }

            let covering = piece_covering_chunks(assets, &start.piece);
            let mut variant_blocks = 0usize;
            let mut blackstone_blocks = 0usize;
            for (pcx, pcz) in covering {
                let clip = ChunkClip::new(pcx, pcz, min_y, max_y).unwrap();
                let proj = plan_ruined_portal_template_chunk(
                    assets,
                    &start,
                    clip,
                    |_| Ok(air),
                    |_, _| Ok(true),
                )
                .expect("plan_ruined_portal_template_chunk");
                variant_blocks += proj.template_blocks.len();
                if !proj.after_successful_template_place.is_empty() {
                    saw_jigsaw_followup = true;
                }
                for b in &proj.template_blocks {
                    let bname = block_name(assets, b.state);
                    assert_ne!(bname, "minecraft:structure_block");
                    if expect_blackstone {
                        assert_ne!(bname, "minecraft:stone_bricks");
                        assert_ne!(bname, "minecraft:iron_bars");
                        if bname.contains("blackstone") || bname == "minecraft:iron_chain" {
                            blackstone_blocks += 1;
                        }
                    }
                    if expect_ocean_floor {
                        assert_ne!(bname, "minecraft:lava");
                    }
                    if matches!(
                        bname,
                        "minecraft:crying_obsidian"
                            | "minecraft:cracked_stone_bricks"
                            | "minecraft:mossy_stone_bricks"
                            | "minecraft:mossy_stone_brick_stairs"
                            | "minecraft:mossy_stone_brick_slab"
                            | "minecraft:mossy_stone_brick_wall"
                            | "minecraft:cracked_polished_blackstone_bricks"
                    ) {
                        saw_aged_or_crying = true;
                    }
                }
            }
            assert!(
                variant_blocks > 20,
                "ruined portal variant {id} must project blocks, got {variant_blocks}"
            );
            if expect_blackstone {
                assert!(
                    blackstone_blocks > 0,
                    "ruined_portal_nether must apply BlackstoneReplaceProcessor"
                );
            }
        }
        assert!(
            saw_aged_or_crying,
            "expected BlockAgeProcessor to emit aged/crying variants"
        );

        // Explicitly verify features_cannot_replace (bedrock skipped), lava non-full-shape preservation,
        // and jigsaw post-place writes across portals.
        let mut checked_bedrock_and_lava = false;
        for cx in 0..32 {
            let start = RuinedPortalStart::selected_start(
                assets,
                "minecraft:ruined_portal",
                RuinedPortalSelection{seed:12345,chunk:[cx,0],min_y:-64,max_y_exclusive:320},
                |_, _, _| Ok(68),
                |_, p| Ok(p[1] <= 66),
                |_| Ok(true),
                |_| Ok(false),
            )
            .unwrap()
            .unwrap();
            let covering = piece_covering_chunks(assets, &start.piece);
            for (pcx, pcz) in covering {
                let clip = ChunkClip::new(pcx, pcz, -64, 320).unwrap();
                let protected = plan_ruined_portal_template_chunk(
                    assets,
                    &start,
                    clip,
                    |_| Ok(bedrock),
                    |_, _| Ok(true),
                )
                .unwrap();
                assert!(
                    protected.template_blocks.is_empty(),
                    "bedrock (minecraft:features_cannot_replace) must block all template writes"
                );
                let lava_non_full = plan_ruined_portal_template_chunk(
                    assets,
                    &start,
                    clip,
                    |_| Ok(lava),
                    |_, _| Ok(false),
                )
                .unwrap();
                for b in &lava_non_full.template_blocks {
                    assert_eq!(b.state, lava, "non-full block over lava must revert to lava");
                }
                if !lava_non_full.template_blocks.is_empty() {
                    checked_bedrock_and_lava = true;
                }
                if !lava_non_full.after_successful_template_place.is_empty() {
                    saw_jigsaw_followup = true;
                }
            }
            if checked_bedrock_and_lava && saw_jigsaw_followup {
                break;
            }
        }
        assert!(checked_bedrock_and_lava);
        assert!(
            saw_jigsaw_followup,
            "pinned ruined portal templates with jigsaw markers must emit post-place writes"
        );

        // Negative guards: unknown portal ID fails closed; valid_biome=false returns Ok(None).
        assert!(RuinedPortalStart::selected_start(
            assets,
            "minecraft:ruined_portal_end",
            RuinedPortalSelection{seed:12345,chunk:[0,0],min_y:-64,max_y_exclusive:320},
            |_, _, _| Ok(64),
            |_, _| Ok(true),
            |_| Ok(true),
            |_| Ok(false)
        )
        .is_err());
        assert!(RuinedPortalStart::selected_start(
            assets,
            "minecraft:ruined_portal",
            RuinedPortalSelection{seed:12345,chunk:[0,0],min_y:-64,max_y_exclusive:320},
            |_, _, _| Ok(64),
            |_, _| Ok(true),
            |_| Ok(false),
            |_| Ok(false)
        )
        .unwrap()
        .is_none());
    }

    #[test]
    fn wg43_jungle_pyramid_and_desert_pyramid_with_cellar_archaeology() {
        let assets = pinned_assets();
        let air = default_state(&assets.transforms, "minecraft:air").unwrap();
        let sand = default_state(&assets.transforms, "minecraft:sand").unwrap();
        let sandstone = default_state(&assets.transforms, "minecraft:sandstone").unwrap();

        // --- Structure 16: minecraft:jungle_pyramid ---
        assert!(JungleTempleStart::selected_start(assets, 12345, 0, 0, 63, false, |_, _| Ok(70))
            .unwrap()
            .is_none());
        assert!(JungleTempleStart::selected_start(assets, 12345, 0, 0, 63, true, |_, _| Ok(60))
            .unwrap()
            .is_none());

        let jungle = JungleTempleStart::selected_start(assets, 12345, 0, 0, 63, true, |_, _| Ok(70))
            .expect("jungle start")
            .expect("valid jungle start");

        let mut jungle_progress = JungleTempleProgress::new();
        let mut jungle_blocks = BTreeMap::<[i32; 3], u32>::new();
        let mut jungle_loots = Vec::new();
        let mut moss_rng = LegacyWorldgenRandom::from_seed(77777);

        for (cx, cz) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
            let clip = ChunkClip::new(cx, cz, -64, 320).unwrap();
            let Some(mut state) = jungle
                .begin_chunk(assets, clip, jungle_progress, |map, _, _| {
                    assert_eq!(map, StructureHeightmap::MotionBlockingNoLeaves);
                    Ok(68)
                })
                .expect("jungle begin_chunk")
            else {
                continue;
            };
            loop {
                match state
                    .next_step(assets, || Ok(moss_rng.next_float()))
                    .expect("jungle next_step")
                {
                    JungleTempleStep::Blocks(batch) => {
                        for w in batch {
                            jungle_blocks.insert(w.position, w.state);
                        }
                    }
                    JungleTempleStep::NativeLoot(intent) => {
                        let expected_table = match intent.flag {
                            JungleLootFlag::Trap1 | JungleLootFlag::Trap2 => {
                                assert!(intent.dispenser_state.is_some());
                                "minecraft:chests/jungle_temple_dispenser"
                            }
                            JungleLootFlag::MainChest | JungleLootFlag::HiddenChest => {
                                assert!(intent.dispenser_state.is_none());
                                "minecraft:chests/jungle_temple"
                            }
                        };
                        assert_eq!(intent.loot_table, expected_table);
                        let be_id = if intent.dispenser_state.is_some() {
                            "minecraft:dispenser"
                        } else {
                            "minecraft:chest"
                        };
                        let mut nbt = new_be_nbt(be_id, intent.position);
                        intent
                            .stamp_created_container(&mut nbt, || 555)
                            .expect("stamp jungle container");
                        assert_eq!(nbt.get_str("LootTable"), Some(expected_table));
                        jungle_loots.push(intent);
                        state
                            .complete_loot(JungleLootReceipt {
                                flag: intent.flag,
                                position: intent.position,
                                placed: true,
                            })
                            .expect("complete_loot");
                    }
                    JungleTempleStep::Finished(done) => {
                        jungle_progress = done;
                        break;
                    }
                }
            }
        }
        assert_eq!(jungle_progress.ground_y, Some(68));
        assert_eq!(jungle_progress.placed, [true; 4]);
        assert_eq!(jungle_loots.len(), 4);
        let jungle_names: BTreeSet<&str> = jungle_blocks
            .values()
            .map(|&s| block_name(assets, s))
            .collect();
        for required in [
            "minecraft:cobblestone",
            "minecraft:mossy_cobblestone",
            "minecraft:chiseled_stone_bricks",
            "minecraft:tripwire_hook",
            "minecraft:tripwire",
            "minecraft:redstone_wire",
            "minecraft:lever",
            "minecraft:sticky_piston",
            "minecraft:repeater",
            "minecraft:vine",
        ] {
            assert!(
                jungle_names.contains(required),
                "jungle pyramid missing expected block {required}"
            );
        }

        // Negative poison guard: invalid RNG float >= 1.0 fails closed and poisons chunk.
        let mut bad_jungle = jungle
            .begin_chunk(
                assets,
                ChunkClip::new(0, 0, -64, 320).unwrap(),
                JungleTempleProgress::new(),
                |_, _, _| Ok(68),
            )
            .unwrap()
            .unwrap();
        assert!(bad_jungle.next_step(assets, || Ok(1.0)).is_err());
        assert!(bad_jungle.next_step(assets, || Ok(0.5)).is_err());

        // --- Structure 17: minecraft:desert_pyramid + cellar archaeology ---
        assert!(DesertPyramidStart::selected_start(assets, 12345, 0, 0, 63, false, |_, _| Ok(70))
            .unwrap()
            .is_none());
        assert!(DesertPyramidStart::selected_start(assets, 12345, 0, 0, 63, true, |_, _| Ok(62))
            .unwrap()
            .is_none());

        let desert =
            DesertPyramidStart::selected_start(assets, 12345, 0, 0, 63, true, |_, _| Ok(70))
                .expect("desert pyramid start")
                .expect("valid desert start");

        let mut desert_progress = DesertPyramidProgress::default();
        let mut desert_main_blocks = BTreeMap::<[i32; 3], u32>::new();
        let mut desert_cellar_blocks = BTreeMap::<[i32; 3], u32>::new();
        let mut desert_chest_dirs = BTreeSet::new();
        let mut total_archaeology = Vec::new();
        let mut total_arch_suspicious = 0usize;
        let mut total_arch_sand = 0usize;
        let mut roof_rng = LegacyWorldgenRandom::from_seed(88888);

        for (cx, cz) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
            let clip = ChunkClip::new(cx, cz, -64, 320).unwrap();
            let mut main = desert
                .begin_chunk(
                    assets,
                    clip,
                    desert_progress,
                    |bound| {
                        assert_eq!(bound, 3);
                        Ok(1)
                    },
                    |map, _, _| {
                        assert_eq!(map, StructureHeightmap::MotionBlockingNoLeaves);
                        Ok(68)
                    },
                    |p| {
                        Ok(StructureSupportBlock {
                            state: if p[1] >= 60 { air } else { sandstone },
                            liquid: false,
                        })
                    },
                )
                .expect("desert begin_chunk");

            for w in &main.blocks {
                desert_main_blocks.insert(w.position, w.state);
            }
            let pending_chests = main.chests.clone();
            for chest in &pending_chests {
                assert_eq!(chest.loot.loot_table, "minecraft:chests/desert_pyramid");
                assert!(desert_chest_dirs.insert(chest.direction_id));
                main.complete_chest(chest.direction_id, chest.loot.position, true)
                    .expect("complete desert chest");
            }
            let cellar = main
                .finish_cellar(
                    assets,
                    12345,
                    true,
                    || Ok(roof_rng.next_float()),
                    |_| Ok(sandstone),
                )
                .expect("finish_cellar");
            desert_progress = cellar.progress;
            for w in cellar.blocks {
                desert_cellar_blocks.insert(w.position, w.state);
            }
            for w in cellar.archaeology_blocks {
                let name = block_name(assets, w.state);
                if name == "minecraft:suspicious_sand" {
                    total_arch_suspicious += 1;
                } else if name == "minecraft:sand" {
                    total_arch_sand += 1;
                } else {
                    panic!("unexpected desert archaeology block {name}");
                }
            }
            total_archaeology.extend(cellar.archaeology);
        }

        assert_eq!(desert_progress.height_position, Some(68));
        assert_eq!(desert_progress.origin_y, Some(67));
        assert_eq!(desert_progress.chests, [true; 4]);
        assert_eq!(desert_chest_dirs, BTreeSet::from([0, 1, 2, 3]));

        let main_names: BTreeSet<&str> = desert_main_blocks
            .values()
            .map(|&s| block_name(assets, s))
            .collect();
        for required in [
            "minecraft:sandstone",
            "minecraft:cut_sandstone",
            "minecraft:chiseled_sandstone",
            "minecraft:orange_terracotta",
            "minecraft:blue_terracotta",
            "minecraft:sandstone_stairs",
            "minecraft:sandstone_slab",
            "minecraft:stone_pressure_plate",
            "minecraft:tnt",
        ] {
            assert!(
                main_names.contains(required),
                "desert pyramid missing expected block {required}"
            );
        }
        let tnt_count = desert_main_blocks
            .values()
            .filter(|&&s| block_name(assets, s) == "minecraft:tnt")
            .count();
        assert_eq!(tnt_count, 9, "desert pyramid trap pit must place exactly 9 TNT blocks");
        assert!(!desert_cellar_blocks.is_empty());

        // Cellar archaeology: 1 roof + 5..=7 shuffled candidates = 6..=8 suspicious_sand blocks total across all chunks.
        assert!(
            (6..=8).contains(&total_archaeology.len()),
            "expected 6..=8 desert cellar archaeology intents, got {}",
            total_archaeology.len()
        );
        assert_eq!(total_arch_suspicious, total_archaeology.len());
        assert!(total_arch_sand > 0, "non-selected cellar candidates must become sand");
        let mut unique_arch_pos = BTreeSet::new();
        for intent in &total_archaeology {
            assert_eq!(intent.loot_table, "minecraft:archaeology/desert_pyramid");
            assert!(unique_arch_pos.insert(intent.position));
            let [x, y, z] = intent.position;
            let expected_seed =
                ((i64::from(x) & 0x3ffffff) << 38) | ((i64::from(z) & 0x3ffffff) << 12) | (i64::from(y) & 0xfff);
            assert_eq!(intent.loot_seed, expected_seed);

            let mut brush_nbt = new_be_nbt("minecraft:brushable_block", intent.position);
            intent
                .stamp_created_brushable(&mut brush_nbt)
                .expect("stamp brushable block");
            assert_eq!(
                brush_nbt.get_str("LootTable"),
                Some("minecraft:archaeology/desert_pyramid")
            );
            assert_eq!(brush_nbt.get_long("LootTableSeed"), Some(expected_seed));
            assert!(intent.stamp_created_brushable(&mut brush_nbt).is_err());
        }

        // Negative guard: finish_cellar refuses when a chest receipt is still pending.
        let pending_main = desert
            .begin_chunk(
                assets,
                ChunkClip::new(0, 0, -64, 320).unwrap(),
                DesertPyramidProgress::default(),
                |_| Ok(0),
                |_, _, _| Ok(68),
                |_| Ok(StructureSupportBlock { state: sand, liquid: false }),
            )
            .unwrap();
        assert!(!pending_main.chests.is_empty());
        assert!(pending_main
            .finish_cellar(assets, 12345, false, || Ok(0.5), |_| Ok(sandstone))
            .is_err());
    }
}
