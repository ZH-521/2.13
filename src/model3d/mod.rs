//! 3D models: Asobo GLB in, X-Plane OBJ8 out.

pub mod anim;
pub mod flood;
pub mod glb;
pub mod obj8;

pub use glb::{load_glb, load_glb_clocked, load_glb_playing, load_glb_rigged, AlphaMode, Material, Mesh, Model, ModelError, MovingPart, Rig, RigPart, Vertex};
pub use obj8::{
    DrapedLayer, LodPart, ObjOptions, TextureKey, split_by_texture,
    split_by_texture_glowing, write_obj8, write_obj8_lods, write_obj8_lods_to,
};
