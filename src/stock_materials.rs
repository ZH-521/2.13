//! The MSFS stock ground materials, by GUID: what a taxi path's material
//! says about its class and shade when the material is not on this PC.
//!
//! A taxi path of an MSFS airport names the ground material it is painted
//! with by GUID, and its BGL surface byte says nothing: it is 0 (concrete) on
//! the paths of 16 of the 17 packs measured. The materials are the simulator's
//! own: Taxi_Asphalt (dark asphalt) on Dubai's, Doha's and Stockholm
//! Arlanda's paths, Taxi_Concrete on Frankfurt's. MSFS 2024 streams its stock
//! libraries, so this PC's catalog (`materials::MaterialCatalog`, which reads
//! an MSFS 2020 install) lacks them, and the converter wrote every such path
//! as plain concrete: Dubai's 949 painted paths, asphalt in MSFS, came out as
//! plain concrete rows.
//!
//! The table is data, as the stock light table is (`stock_lights`): every row
//! of the MSFS 2024 stock ground material listing (GUID, name, physics
//! surface type, the mean colour of the material's texture) that
//! `materials::classify_ground` maps to a pavement class from its name and
//! surface type, 195 of the 421 rows. Rows it maps to a decal (135) or cannot
//! class (88) are left out, and so are the three rows with no mean colour
//! (nothing to shade from). The class is stored with the row and a test holds
//! it equal to what `classify_ground` says today, so a change of that function
//! shows as a failing test, not as a silent drift of the table. The names are
//! kept to read the table by; nothing looks a material up by its name.
//!
//! The mean colour is taken for what `materials::brightness` would measure
//! from the texture (a small mip, texels of alpha 8 and up, Rec. 601 luma):
//! the textures are not on this PC, so that is unchecked.
//!
//! Regenerate with `cargo run --release --example stocktablegen -- <listing.tsv>`
//! when the simulator adds materials.

use std::collections::HashMap;
use std::sync::OnceLock;

use crate::bgl::guid::Guid;
use crate::model::{luma, Surface};

/// One stock ground material of the listing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StockMaterial {
    /// The GUID a record names it by, as the material libraries write it.
    pub guid: &'static str,
    pub name: &'static str,
    /// The material's physics surface type (`SurfaceType` of its library entry).
    pub surface_type: &'static str,
    /// 8-bit sRGB mean of the material's texture.
    pub mean: [u8; 3],
    /// What `materials::classify_ground` makes of `name` and `surface_type`.
    pub surface: Surface,
}

/// Every stock material that is pavement or ground, by GUID.
#[rustfmt::skip]
pub static STOCK_MATERIALS: &[StockMaterial] = &[
    StockMaterial { guid: "{8f34bcdf-6387-4e59-a195-18d1dc1d2aee}", name: "Aso_Asphalt", surface_type: "ASPHALT", mean: [59, 57, 55], surface: Surface::Asphalt },
    StockMaterial { guid: "{a24c7f85-3301-4fb2-8a36-935ef62627d1}", name: "Aso_Bitumous", surface_type: "ASPHALT", mean: [56, 54, 52], surface: Surface::Asphalt },
    StockMaterial { guid: "{cff92545-647b-4914-bac6-a79f179aaf36}", name: "Aso_Cement", surface_type: "CONCRETE", mean: [112, 107, 102], surface: Surface::Concrete },
    StockMaterial { guid: "{c74f0d6e-1762-413e-8be8-62a85c6c96a2}", name: "Aso_Concrete", surface_type: "CONCRETE", mean: [117, 114, 109], surface: Surface::Concrete },
    StockMaterial { guid: "{08e28bd3-c421-4a30-8ce7-528f765c06e9}", name: "Aso_Flat", surface_type: "ASPHALT", mean: [127, 127, 127], surface: Surface::Asphalt },
    StockMaterial { guid: "{c055be3d-57d8-4fbd-9259-b6f4b4c54b2d}", name: "Aso_Macadam", surface_type: "CONCRETE", mean: [89, 87, 84], surface: Surface::Asphalt },
    StockMaterial { guid: "{aba63cdb-4a4c-40ae-adb7-186e24ac1baa}", name: "ASO_Pyramid", surface_type: "ASPHALT", mean: [127, 127, 127], surface: Surface::Asphalt },
    StockMaterial { guid: "{55e80cac-3bc7-4f39-b2e2-9fc475bee091}", name: "Aso_Square", surface_type: "ASPHALT", mean: [127, 127, 127], surface: Surface::Asphalt },
    StockMaterial { guid: "{72b6bc24-c6af-445e-969c-4d4f17a0edf5}", name: "Aso_Tarmac", surface_type: "CONCRETE", mean: [69, 66, 64], surface: Surface::Asphalt },
    StockMaterial { guid: "{04b7052b-d366-48af-895a-06e464d4be97}", name: "Asphalt01_Brown", surface_type: "ASPHALT", mean: [109, 101, 92], surface: Surface::Asphalt },
    StockMaterial { guid: "{ad436bad-92c8-4ae8-81b2-212093488078}", name: "Asphalt02_Orange", surface_type: "ASPHALT", mean: [133, 103, 64], surface: Surface::Asphalt },
    StockMaterial { guid: "{a98fafa4-2b6a-4f62-af27-e4448e313c40}", name: "Asphalt05_BLack", surface_type: "ASPHALT", mean: [50, 47, 45], surface: Surface::Asphalt },
    StockMaterial { guid: "{052fefb1-11e3-4951-b5c4-d93ce253fd9e}", name: "Asphalt10", surface_type: "ASPHALT", mean: [121, 121, 121], surface: Surface::Asphalt },
    StockMaterial { guid: "{68432c5b-d8fa-4228-91fa-7290fd7eda01}", name: "Asphalt_Generic", surface_type: "ASPHALT", mean: [111, 108, 104], surface: Surface::Asphalt },
    StockMaterial { guid: "{13490acf-1472-4872-9c80-429ac7b52166}", name: "Asphalt_Generic02", surface_type: "ASPHALT", mean: [111, 107, 101], surface: Surface::Asphalt },
    StockMaterial { guid: "{37af92fe-a9ca-4a6a-aa94-5edaa61aec86}", name: "Asphalt_Generic03", surface_type: "ASPHALT", mean: [74, 71, 69], surface: Surface::Asphalt },
    StockMaterial { guid: "{69614fc6-efcd-4522-8122-08cfb3204316}", name: "Asphalt_Generic05", surface_type: "ASPHALT", mean: [84, 84, 82], surface: Surface::Asphalt },
    StockMaterial { guid: "{d624d61f-0a37-4cdc-9602-6711e326d4d4}", name: "Asphalt_Generic06", surface_type: "ASPHALT", mean: [91, 91, 89], surface: Surface::Asphalt },
    StockMaterial { guid: "{68b595bd-65e2-402a-b6a6-25dfbc926c95}", name: "Asphalt_Generique04", surface_type: "CONCRETE", mean: [81, 81, 80], surface: Surface::Asphalt },
    StockMaterial { guid: "{2111b6d7-4471-4863-92fd-9fa56aab0cb0}", name: "Asphalt_Green", surface_type: "ASPHALT", mean: [19, 70, 54], surface: Surface::Asphalt },
    StockMaterial { guid: "{5999a15f-f9b2-44c5-a54c-c2b2be460492}", name: "Asphalt_Pattern01", surface_type: "ASPHALT", mean: [137, 131, 127], surface: Surface::Asphalt },
    StockMaterial { guid: "{d6168fd8-799f-43cc-adc4-b77030d7b7d5}", name: "Asphalt_Pattern02", surface_type: "ASPHALT", mean: [116, 110, 105], surface: Surface::Asphalt },
    StockMaterial { guid: "{91a31c64-a7d5-47a7-aef5-3e7b9614c4bb}", name: "Asphalt_POM", surface_type: "ASPHALT", mean: [47, 44, 42], surface: Surface::Asphalt },
    StockMaterial { guid: "{a37f836f-9b10-4127-838e-e73dec12a08b}", name: "Asphalt_Road01", surface_type: "ASPHALT", mean: [107, 107, 107], surface: Surface::Asphalt },
    StockMaterial { guid: "{83612162-c9a1-4e1e-a783-1a725e9a2b3f}", name: "Asphalt_Road02", surface_type: "ASPHALT", mean: [101, 100, 103], surface: Surface::Asphalt },
    StockMaterial { guid: "{27c94335-87ab-4fbe-98fe-b16997a362be}", name: "Asphalt_Stripe01", surface_type: "ASPHALT", mean: [99, 98, 100], surface: Surface::Asphalt },
    StockMaterial { guid: "{93ebcb82-56f2-4f47-9413-0279381d58e4}", name: "Asphalt_Stripe02", surface_type: "ASPHALT", mean: [76, 76, 75], surface: Surface::Asphalt },
    StockMaterial { guid: "{145118e4-731d-42cb-bc8d-5762fbf287f7}", name: "Asphalt_StripeDirt01", surface_type: "ASPHALT", mean: [50, 50, 49], surface: Surface::Asphalt },
    StockMaterial { guid: "{a15c5fdb-05d5-4dea-822a-07a94c57ce93}", name: "asphalt_vincent", surface_type: "ASPHALT", mean: [126, 134, 154], surface: Surface::Asphalt },
    StockMaterial { guid: "{dea6e239-1c2b-4a58-ae41-89e07fe6e69e}", name: "Asphalt_White", surface_type: "ASPHALT", mean: [166, 166, 166], surface: Surface::Asphalt },
    StockMaterial { guid: "{a595d335-a6a9-42a2-9057-6545402474a1}", name: "AsphaltFloor_Clean01", surface_type: "CONCRETE", mean: [170, 166, 160], surface: Surface::Asphalt },
    StockMaterial { guid: "{64142dee-faf2-4c57-8899-cc8150688df5}", name: "AsphaltFloor_Damaged01", surface_type: "ASPHALT", mean: [156, 150, 140], surface: Surface::Asphalt },
    StockMaterial { guid: "{0d7dfd04-b3a3-47a9-a710-074276b6db26}", name: "AsphaltFloor_Dirt01", surface_type: "CONCRETE", mean: [159, 153, 143], surface: Surface::Asphalt },
    StockMaterial { guid: "{8b456750-735d-4fc2-95c2-1b6bc32ced07}", name: "AsphaltFloorDirt02", surface_type: "CONCRETE", mean: [210, 201, 193], surface: Surface::Asphalt },
    StockMaterial { guid: "{77f9a558-fc00-4667-8f70-f9e191de2992}", name: "AsphaltRough01", surface_type: "CONCRETE", mean: [112, 107, 107], surface: Surface::Asphalt },
    StockMaterial { guid: "{5f176ece-1d3c-4f09-90e6-767e651d5fda}", name: "AsphaltStripeClean01_Light", surface_type: "ASPHALT", mean: [129, 130, 134], surface: Surface::Asphalt },
    StockMaterial { guid: "{c41dcf17-5f56-40ec-b601-246cade75d8b}", name: "CEMENTDIRT01", surface_type: "CONCRETE", mean: [112, 107, 102], surface: Surface::Concrete },
    StockMaterial { guid: "{6b1c068c-a333-4b5b-87b2-d95d77f0cb0b}", name: "ClayRough", surface_type: "CLAY", mean: [55, 44, 33], surface: Surface::Dirt },
    StockMaterial { guid: "{b8ae2c8a-f4d2-47d1-b272-c394f003793c}", name: "CobblestoneMedieval", surface_type: "CONCRETE", mean: [77, 70, 61], surface: Surface::Concrete },
    StockMaterial { guid: "{6f5d5163-b9a9-4117-9afb-9fd10ce83860}", name: "CobblestoneMedieval_POM", surface_type: "CONCRETE", mean: [77, 70, 61], surface: Surface::Concrete },
    StockMaterial { guid: "{141fa97f-4b4f-477e-848d-989cc534031b}", name: "Concrete11", surface_type: "CONCRETE", mean: [136, 136, 136], surface: Surface::Concrete },
    StockMaterial { guid: "{dbaacfdb-a103-4fbf-85a7-581ca0a4a949}", name: "Concrete_POM", surface_type: "CONCRETE", mean: [96, 92, 87], surface: Surface::Concrete },
    StockMaterial { guid: "{bc96e08e-86f6-4ed7-85c9-2847be14c27b}", name: "ConcreteBare", surface_type: "CONCRETE", mean: [98, 98, 98], surface: Surface::Concrete },
    StockMaterial { guid: "{361cc0cd-4a11-4e23-aaf8-3c1ec1054423}", name: "ConcreteDirt01", surface_type: "CONCRETE", mean: [134, 125, 115], surface: Surface::Concrete },
    StockMaterial { guid: "{b612d6bc-9c46-47e5-9f9b-b0c11aa48811}", name: "CONCRETEGRAVEL01", surface_type: "CONCRETE", mean: [99, 98, 87], surface: Surface::Concrete },
    StockMaterial { guid: "{d3d81e35-29bb-4295-9576-5d8821d87cda}", name: "ConcreteMoss01", surface_type: "CONCRETE", mean: [122, 121, 114], surface: Surface::Concrete },
    StockMaterial { guid: "{deecb5d9-1adf-4f82-b4a6-cc6bc4353e1f}", name: "ConcreteSand01", surface_type: "CONCRETE", mean: [198, 178, 148], surface: Surface::Concrete },
    StockMaterial { guid: "{f6fcf674-cc5c-4aa1-a297-7ffff94e644d}", name: "DarkAsphalt", surface_type: "ASPHALT", mean: [69, 66, 64], surface: Surface::Asphalt },
    StockMaterial { guid: "{1b559c59-3ff0-4e1f-a413-53f6645c3a3d}", name: "Fjord", surface_type: "DIRT", mean: [86, 90, 83], surface: Surface::Dirt },
    StockMaterial { guid: "{e1ff89b2-92e9-4c7a-a765-67d90ea0ce1a}", name: "FjordCliff", surface_type: "DIRT", mean: [102, 89, 85], surface: Surface::Dirt },
    StockMaterial { guid: "{cc4d0698-e3ca-47bd-ab5e-480392e891af}", name: "FjordGrass", surface_type: "SHORT_GRASS", mean: [64, 78, 31], surface: Surface::Grass },
    StockMaterial { guid: "{197607c9-565a-40f7-9a72-bb2f0e11fb32}", name: "FjordGravel", surface_type: "GRAVEL", mean: [72, 76, 66], surface: Surface::Gravel },
    StockMaterial { guid: "{e44c700a-8f3a-439e-8691-c0f31a63b8cc}", name: "FjordRubble", surface_type: "GRAVEL", mean: [86, 88, 76], surface: Surface::Gravel },
    StockMaterial { guid: "{ea2cd057-000d-423c-80ac-deddc1bd7a67}", name: "Forest01", surface_type: "GRASS", mean: [97, 112, 58], surface: Surface::Grass },
    StockMaterial { guid: "{2575a2ab-b124-4f7f-9290-7245c5248264}", name: "ForestMoss_POM", surface_type: "GRASS", mean: [49, 54, 9], surface: Surface::Grass },
    StockMaterial { guid: "{3b9582bb-d3b5-406e-95f0-8258df6453e8}", name: "GAYA_Asph01", surface_type: "ASPHALT", mean: [59, 56, 56], surface: Surface::Asphalt },
    StockMaterial { guid: "{94a99f09-4fbc-4a31-bb91-5ad12df0e0b1}", name: "GAYA_Tile_Dirt", surface_type: "ASPHALT", mean: [121, 114, 102], surface: Surface::Dirt },
    StockMaterial { guid: "{2b809652-f4c3-4622-a698-9debd0b8a0a7}", name: "Grass02", surface_type: "GRASS", mean: [93, 90, 61], surface: Surface::Grass },
    StockMaterial { guid: "{120222f7-e840-4797-9225-a3529bfc3d66}", name: "Grass02Noflag", surface_type: "UNDEFINED", mean: [93, 90, 61], surface: Surface::Grass },
    StockMaterial { guid: "{43e7e61a-16bf-49b5-aa3f-be7ad969b1fc}", name: "Grass07", surface_type: "GRASS", mean: [98, 113, 64], surface: Surface::Grass },
    StockMaterial { guid: "{6780b01a-9a3d-4a46-a5da-9c4338beab87}", name: "grass_01", surface_type: "UNDEFINED", mean: [72, 86, 57], surface: Surface::Grass },
    StockMaterial { guid: "{7cf46d6e-d7c2-46c7-b8af-48ca8e69efa2}", name: "Grass_Jima", surface_type: "GRASS", mean: [49, 68, 42], surface: Surface::Grass },
    StockMaterial { guid: "{991e29e5-2029-41ec-903f-d9040df88688}", name: "Grass_Lawn", surface_type: "GRASS", mean: [77, 77, 46], surface: Surface::Grass },
    StockMaterial { guid: "{f63e408d-47c3-4d3c-947d-97977a5ed73c}", name: "Grass_LEMD", surface_type: "DIRT", mean: [84, 71, 54], surface: Surface::Grass },
    StockMaterial { guid: "{d08c81a2-8706-4547-8ead-cf4356345a61}", name: "Grass_Mousa", surface_type: "GRASS", mean: [50, 52, 42], surface: Surface::Grass },
    StockMaterial { guid: "{fb39ad3e-db27-48c9-812c-815b0ed074fc}", name: "GrassGround01", surface_type: "GRASS", mean: [127, 133, 85], surface: Surface::Grass },
    StockMaterial { guid: "{6cf192bf-3687-4616-9972-e4ce0d391131}", name: "GrassGround02", surface_type: "GRASS", mean: [78, 85, 49], surface: Surface::Grass },
    StockMaterial { guid: "{7bfbb0b3-69b6-412a-a316-ac50caed3798}", name: "GrassGround03", surface_type: "GRASS", mean: [98, 113, 64], surface: Surface::Grass },
    StockMaterial { guid: "{0ed4c8f8-134e-427a-81fb-46a6bad1c4d4}", name: "GrassGround04", surface_type: "GRASS", mean: [117, 134, 81], surface: Surface::Grass },
    StockMaterial { guid: "{b8d6cc1d-dea9-4a20-8bb6-123149776a7c}", name: "GrassGround06", surface_type: "GRASS", mean: [88, 99, 42], surface: Surface::Grass },
    StockMaterial { guid: "{7b69c599-7309-4465-b856-502fc4616b73}", name: "GrassGround_02_NoComp", surface_type: "UNDEFINED", mean: [78, 85, 49], surface: Surface::Grass },
    StockMaterial { guid: "{9e7a4a2e-32c0-4495-bddf-79b24afb25ed}", name: "Gravel01", surface_type: "CONCRETE", mean: [155, 149, 141], surface: Surface::Gravel },
    StockMaterial { guid: "{05c575ab-4367-42aa-963f-f0f1eacbc400}", name: "GravelGround01", surface_type: "UNDEFINED", mean: [37, 36, 32], surface: Surface::Gravel },
    StockMaterial { guid: "{779da5c3-0154-46d6-adc1-b471f61add2c}", name: "Gray_Square", surface_type: "CONCRETE", mean: [152, 152, 152], surface: Surface::Concrete },
    StockMaterial { guid: "{a0c3b9db-93f1-474a-b51f-9a61a41acd40}", name: "Groud_sand", surface_type: "DIRT", mean: [129, 119, 91], surface: Surface::Dirt },
    StockMaterial { guid: "{4fae602c-085b-4dcf-b741-8ebd64243cba}", name: "Ground01", surface_type: "CONCRETE", mean: [130, 130, 130], surface: Surface::Concrete },
    StockMaterial { guid: "{1320fd60-8702-4cd8-92a7-346af2860592}", name: "Ground_Forest1", surface_type: "GRASS", mean: [61, 54, 31], surface: Surface::Grass },
    StockMaterial { guid: "{2e38d1f9-c31f-4a21-b4aa-c1e9d52f9d22}", name: "Ground_Grass_POM", surface_type: "WATER", mean: [44, 53, 32], surface: Surface::Grass },
    StockMaterial { guid: "{8c51c99c-be4c-4b9c-b049-2699850192c1}", name: "Ground_Grass_Pomm", surface_type: "GRASS", mean: [44, 53, 32], surface: Surface::Grass },
    StockMaterial { guid: "{8c854d03-040d-4a4c-8eef-192aaf313d62}", name: "Ground_Gravel1", surface_type: "UNDEFINED", mean: [58, 55, 51], surface: Surface::Gravel },
    StockMaterial { guid: "{b9e36765-34e0-4ea1-9598-8f0946b7dadd}", name: "Ground_GravelBlack", surface_type: "CONCRETE", mean: [58, 55, 51], surface: Surface::Gravel },
    StockMaterial { guid: "{bc49307e-ed37-41ee-a597-caa965439fbf}", name: "Ground_RockyMossy1", surface_type: "GRASS", mean: [76, 71, 50], surface: Surface::Grass },
    StockMaterial { guid: "{022e3704-7c02-4f5e-9e3b-a6acc8500e3b}", name: "MudSand", surface_type: "UNDEFINED", mean: [89, 79, 63], surface: Surface::Dirt },
    StockMaterial { guid: "{06c65325-bd2e-41f8-a062-710dc32e42e4}", name: "PaintRough01", surface_type: "CONCRETE", mean: [237, 236, 236], surface: Surface::Concrete },
    StockMaterial { guid: "{9e0f69b9-0132-4220-8903-753775898ced}", name: "Patch01", surface_type: "CONCRETE", mean: [156, 149, 139], surface: Surface::Concrete },
    StockMaterial { guid: "{c1ad083a-e53f-4885-85dd-0034fbd4f373}", name: "Patch02", surface_type: "CONCRETE", mean: [168, 161, 155], surface: Surface::Concrete },
    StockMaterial { guid: "{6f2b8f2c-c1ce-4bc0-8e72-51fa5afca3dd}", name: "Patch03", surface_type: "CONCRETE", mean: [187, 185, 183], surface: Surface::Concrete },
    StockMaterial { guid: "{22e3eb45-5b3e-41be-9c36-c4e959a40295}", name: "Patch04", surface_type: "CONCRETE", mean: [139, 141, 136], surface: Surface::Concrete },
    StockMaterial { guid: "{f380d264-5809-40d4-9790-981b22a20cf3}", name: "Patch05", surface_type: "CONCRETE", mean: [150, 152, 136], surface: Surface::Concrete },
    StockMaterial { guid: "{f951dfe4-b475-4e33-9f3a-0cee6a186b0a}", name: "Patch06", surface_type: "CONCRETE", mean: [145, 149, 152], surface: Surface::Concrete },
    StockMaterial { guid: "{a59cae8b-94d0-442d-922b-e7414849ca27}", name: "Patch07", surface_type: "CONCRETE", mean: [174, 174, 172], surface: Surface::Concrete },
    StockMaterial { guid: "{ef1c8632-7b31-4016-b768-a042e9322bf3}", name: "POM_DEBUG", surface_type: "ASPHALT", mean: [107, 83, 57], surface: Surface::Asphalt },
    StockMaterial { guid: "{169696ca-0ec8-4334-9f74-bcb153be2a22}", name: "QuarySlope_POM", surface_type: "CLAY", mean: [90, 79, 68], surface: Surface::Dirt },
    StockMaterial { guid: "{6d6c0e2e-71e8-4ff9-9df0-5e775707772b}", name: "RenoStead_Environment01", surface_type: "DIRT", mean: [70, 66, 62], surface: Surface::Dirt },
    StockMaterial { guid: "{95bad027-1b8b-423e-9f40-f0aea339f949}", name: "RenoStead_Environment02", surface_type: "DIRT", mean: [170, 155, 131], surface: Surface::Dirt },
    StockMaterial { guid: "{3a079b16-86fd-41c5-893d-3a5dab97bccb}", name: "Road02", surface_type: "ASPHALT", mean: [126, 134, 154], surface: Surface::Asphalt },
    StockMaterial { guid: "{92e392d5-16af-46d5-acde-03862639febe}", name: "Road_Asphalt", surface_type: "ASPHALT", mean: [72, 67, 64], surface: Surface::Asphalt },
    StockMaterial { guid: "{86de8730-2340-45cc-aac5-5eb62d10f674}", name: "Road_Asphalt_POM", surface_type: "ASPHALT", mean: [72, 67, 64], surface: Surface::Asphalt },
    StockMaterial { guid: "{97479917-c819-4312-91ad-e5ce269cfb43}", name: "Rock01", surface_type: "CONCRETE", mean: [92, 79, 75], surface: Surface::Concrete },
    StockMaterial { guid: "{23954c86-c6cf-461a-aa55-c3dd15653455}", name: "RockQuarry", surface_type: "CLAY", mean: [82, 74, 64], surface: Surface::Dirt },
    StockMaterial { guid: "{b5363d6b-2e09-42f5-8d50-32a4c1aeef32}", name: "RR_ApronAirport_01", surface_type: "CONCRETE", mean: [89, 89, 90], surface: Surface::Concrete },
    StockMaterial { guid: "{f922221c-ac9a-4bce-a61c-7538de871a22}", name: "RR_GroundPart01", surface_type: "ASPHALT", mean: [82, 81, 78], surface: Surface::Asphalt },
    StockMaterial { guid: "{5f1eccea-89ec-4d00-aef7-20e107bb1c18}", name: "RR_GroundRunway01", surface_type: "ASPHALT", mean: [148, 154, 148], surface: Surface::Asphalt },
    StockMaterial { guid: "{03b0ce9c-8f9a-49ac-b41d-05c48eb039a4}", name: "RR_Tile_airport_02", surface_type: "CONCRETE", mean: [90, 89, 89], surface: Surface::Concrete },
    StockMaterial { guid: "{46b92002-8b23-4b13-844a-b202746f59b8}", name: "RR_tile_apron_01", surface_type: "CONCRETE", mean: [82, 83, 84], surface: Surface::Concrete },
    StockMaterial { guid: "{ff9a6cb4-b0ac-4b19-a0c6-2949da0efeab}", name: "RR_tile_apronbrown02", surface_type: "CONCRETE", mean: [81, 82, 84], surface: Surface::Concrete },
    StockMaterial { guid: "{9f12b94b-e4ae-45cd-8214-0aecfe4a4fc1}", name: "RR_Tile_road-04", surface_type: "CONCRETE", mean: [104, 109, 111], surface: Surface::Concrete },
    StockMaterial { guid: "{8cd7e7f6-fdf7-4d9c-8e48-e8f08f1b1ed3}", name: "RR_TileDirt01", surface_type: "UNDEFINED", mean: [81, 82, 84], surface: Surface::Dirt },
    StockMaterial { guid: "{b1039ad8-3fd6-4f4a-88b1-37dd627e3ce8}", name: "Rubble_POM", surface_type: "CLAY", mean: [110, 103, 100], surface: Surface::Dirt },
    StockMaterial { guid: "{6e1d85a7-7c19-4989-baf1-7c913878b637}", name: "Runway_Asphalt01", surface_type: "ASPHALT", mean: [112, 107, 107], surface: Surface::Asphalt },
    StockMaterial { guid: "{5507cac5-8b05-41bc-a256-e27e4dc43cc8}", name: "Runway_Asphalt02", surface_type: "ASPHALT", mean: [127, 121, 125], surface: Surface::Asphalt },
    StockMaterial { guid: "{ec765684-b6d6-448e-8768-d304144b1948}", name: "Runway_Asphalt03", surface_type: "ASPHALT", mean: [83, 83, 84], surface: Surface::Asphalt },
    StockMaterial { guid: "{6830586b-4f6a-417a-9d54-ec532b72dd79}", name: "Runway_Clay", surface_type: "DIRT", mean: [188, 180, 152], surface: Surface::Dirt },
    StockMaterial { guid: "{8862c0d8-5adb-4ba8-952f-7d2e199ce9ac}", name: "Runway_Grass", surface_type: "GRASS", mean: [88, 91, 60], surface: Surface::Grass },
    StockMaterial { guid: "{3badd20b-db52-4c0a-9693-8079adea7178}", name: "SandBeach", surface_type: "SAND", mean: [170, 155, 131], surface: Surface::Dirt },
    StockMaterial { guid: "{903862dd-c41b-4c5a-96ff-26f6df8e514a}", name: "SandStone", surface_type: "UNDEFINED", mean: [73, 65, 52], surface: Surface::Dirt },
    StockMaterial { guid: "{bfe40e55-3266-4884-93b7-5d537f535ca4}", name: "Seqm_Runway01", surface_type: "ASPHALT", mean: [111, 110, 108], surface: Surface::Asphalt },
    StockMaterial { guid: "{8be8d49b-4c65-4bb3-acaa-7a983768c5a4}", name: "Seqm_Runway02", surface_type: "ASPHALT", mean: [96, 92, 91], surface: Surface::Asphalt },
    StockMaterial { guid: "{bad86a97-e757-4257-8327-8dacb05432e2}", name: "Square_01_Beige", surface_type: "CONCRETE", mean: [183, 181, 174], surface: Surface::Concrete },
    StockMaterial { guid: "{76e73db6-bad2-43d6-b748-30640b2977b9}", name: "Square_01_Dark", surface_type: "CONCRETE", mean: [143, 143, 143], surface: Surface::Concrete },
    StockMaterial { guid: "{b280675a-9d30-4a57-8f7c-23badedc8170}", name: "Square_01_Gray", surface_type: "CONCRETE", mean: [93, 93, 93], surface: Surface::Concrete },
    StockMaterial { guid: "{28ab9e86-77c9-40a9-8761-7d191f89f19b}", name: "Square_01_White", surface_type: "CONCRETE", mean: [167, 167, 169], surface: Surface::Concrete },
    StockMaterial { guid: "{d8e4efc6-3cdc-41bc-8398-55c4ff957fb8}", name: "Suwanosejima_Rock_Beach", surface_type: "GRAVEL", mean: [87, 81, 74], surface: Surface::Gravel },
    StockMaterial { guid: "{bb6d7d3c-f321-4efc-a8af-a78cfd8f39b4}", name: "Suwanosejima_Volcano_Crater", surface_type: "DIRT", mean: [82, 77, 70], surface: Surface::Dirt },
    StockMaterial { guid: "{e38a9984-5224-4bd1-89ce-8bb7670327b4}", name: "Suwanosejima_Volcano_Side", surface_type: "DIRT", mean: [77, 73, 67], surface: Surface::Dirt },
    StockMaterial { guid: "{abaf1b82-62ce-42d0-a79e-aa0b5ab368d4}", name: "Taxi_Asphalt", surface_type: "ASPHALT", mean: [130, 127, 124], surface: Surface::Asphalt },
    StockMaterial { guid: "{9c082437-327c-4d8f-a3eb-0abb75da6b4a}", name: "Tile_Concrete01", surface_type: "CONCRETE", mean: [115, 103, 90], surface: Surface::Concrete },
    StockMaterial { guid: "{472498e7-4c4b-4ff3-b4ce-39c82c690244}", name: "Tile_Concrete06_Dirt", surface_type: "CONCRETE", mean: [194, 180, 166], surface: Surface::Concrete },
    StockMaterial { guid: "{fbe4f3ae-d7d6-4ec8-8bc5-5a381c368173}", name: "Tile_Concrete07", surface_type: "CONCRETE", mean: [200, 196, 188], surface: Surface::Concrete },
    StockMaterial { guid: "{9c36502c-9e2e-4b15-90fe-f0ea424ea94e}", name: "Tile_Concrete09", surface_type: "CONCRETE", mean: [144, 144, 144], surface: Surface::Concrete },
    StockMaterial { guid: "{5b1f48d5-961b-469c-8eb7-a8355072d3a4}", name: "Tile_Concrete10", surface_type: "CONCRETE", mean: [150, 144, 135], surface: Surface::Concrete },
    StockMaterial { guid: "{37991caa-138b-4422-9359-1c8290605cc6}", name: "Tile_Concrete11", surface_type: "CONCRETE", mean: [150, 144, 135], surface: Surface::Concrete },
    StockMaterial { guid: "{7967120f-e821-4f15-a113-547811656434}", name: "Tile_Concrete_Gray01", surface_type: "CONCRETE", mean: [210, 209, 208], surface: Surface::Concrete },
    StockMaterial { guid: "{88cbae7f-938f-4207-a78d-fbdb63a5e574}", name: "Tile_Concrete_line_damaged", surface_type: "MACADAM", mean: [136, 133, 131], surface: Surface::Concrete },
    StockMaterial { guid: "{5b0b6693-a94d-4c84-ba9e-c0dcdfc5e63c}", name: "Tile_ConcreteDirt_Gray01", surface_type: "CONCRETE", mean: [171, 170, 169], surface: Surface::Concrete },
    StockMaterial { guid: "{cc7b4532-8c57-407f-9c16-492af7255ccd}", name: "Tile_Concreter07_Dark", surface_type: "CONCRETE", mean: [143, 143, 143], surface: Surface::Concrete },
    StockMaterial { guid: "{abe131ae-68dd-4bb3-a271-0822051efde4}", name: "TileClean01", surface_type: "CONCRETE", mean: [136, 136, 136], surface: Surface::Concrete },
    StockMaterial { guid: "{8e26ddcb-02d6-4436-972e-3d8921c4efb4}", name: "Asphalt", surface_type: "ASPHALT", mean: [83, 81, 79], surface: Surface::Asphalt },
    StockMaterial { guid: "{a99575a0-9260-4514-acb0-4db287af6b55}", name: "Asphalt01", surface_type: "ASPHALT", mean: [83, 81, 79], surface: Surface::Asphalt },
    StockMaterial { guid: "{ee99e882-1362-48e5-8efd-73fe5cfee5b8}", name: "Asphalt01_Joints", surface_type: "ASPHALT", mean: [83, 81, 79], surface: Surface::Asphalt },
    StockMaterial { guid: "{d43c727b-1bbd-455d-bbbe-5eba206620f0}", name: "Asphalt02", surface_type: "ASPHALT", mean: [83, 81, 79], surface: Surface::Asphalt },
    StockMaterial { guid: "{57e8e826-75dc-4d4e-944c-772faebdd298}", name: "Asphalt02_Joints", surface_type: "ASPHALT", mean: [83, 81, 79], surface: Surface::Asphalt },
    StockMaterial { guid: "{e78658e4-b0b9-4acf-86d8-d57c618e5b3e}", name: "Asphalt03", surface_type: "ASPHALT", mean: [83, 81, 79], surface: Surface::Asphalt },
    StockMaterial { guid: "{09b76d7d-3991-4212-a45e-8f7cbf4a17f5}", name: "Asphalt03_Joints", surface_type: "ASPHALT", mean: [83, 81, 79], surface: Surface::Asphalt },
    StockMaterial { guid: "{71972b66-57f4-4346-896f-07b262cefe18}", name: "Asphalt_Blend", surface_type: "ASPHALT", mean: [83, 81, 79], surface: Surface::Asphalt },
    StockMaterial { guid: "{67628f99-a27f-460f-99c1-0e763e4a0e8d}", name: "Asphalt_Joints", surface_type: "ASPHALT", mean: [83, 81, 79], surface: Surface::Asphalt },
    StockMaterial { guid: "{e2a9232e-8846-446d-baa7-e1723aac34ff}", name: "Asphalt_ML", surface_type: "ASPHALT", mean: [83, 81, 79], surface: Surface::Asphalt },
    StockMaterial { guid: "{df30c0bf-6575-4418-afc0-653e441f9048}", name: "Concrete", surface_type: "CONCRETE", mean: [88, 84, 82], surface: Surface::Concrete },
    StockMaterial { guid: "{c9ae97d6-b54e-42d6-8d2a-36ba195d7833}", name: "Concrete_Tiles", surface_type: "CONCRETE", mean: [147, 146, 145], surface: Surface::Concrete },
    StockMaterial { guid: "{dda4bb40-36f4-4cd3-8b2a-46d9c954fe00}", name: "Runway_Gravel_SR", surface_type: "GRAVEL", mean: [109, 105, 100], surface: Surface::Gravel },
    StockMaterial { guid: "{703432ea-57f0-4da2-8c9d-e337020f4d43}", name: "Asphalt_JointsAndSealing01", surface_type: "PAINT", mean: [18, 18, 18], surface: Surface::Asphalt },
    StockMaterial { guid: "{24ec32cf-85a5-4c15-9daf-38febf80266f}", name: "Asphalt_JointsBase01", surface_type: "UNDEFINED", mean: [70, 70, 70], surface: Surface::Asphalt },
    StockMaterial { guid: "{a60bb52c-7e59-4cd5-aaaf-c7f58989192e}", name: "Asphalt_JointsBase01_turned", surface_type: "UNDEFINED", mean: [37, 37, 38], surface: Surface::Asphalt },
    StockMaterial { guid: "{f3286d9b-99f3-42d7-a202-1d09bfb2a577}", name: "Asphalt_Rubble", surface_type: "UNDEFINED", mean: [154, 142, 128], surface: Surface::Asphalt },
    StockMaterial { guid: "{a1ab695a-f1fc-4f25-978c-d273186de3bd}", name: "Asphalt_Variation01", surface_type: "UNDEFINED", mean: [111, 108, 104], surface: Surface::Asphalt },
    StockMaterial { guid: "{405588bd-4e86-4071-805e-85167fb98c5e}", name: "Asphalt_Variation02", surface_type: "UNDEFINED", mean: [116, 110, 105], surface: Surface::Asphalt },
    StockMaterial { guid: "{d71e405d-0438-464c-a6a6-3dc683b2bfca}", name: "Asphalt_Variation03", surface_type: "UNDEFINED", mean: [137, 131, 127], surface: Surface::Asphalt },
    StockMaterial { guid: "{0cf77421-0a70-43e3-aad2-5131330a5edf}", name: "Concrete_Tiles_01_Base", surface_type: "UNDEFINED", mean: [147, 146, 146], surface: Surface::Concrete },
    StockMaterial { guid: "{38891bf2-5637-49cc-9008-85aeb04b8ded}", name: "Concrete_Tiles_01_Detail", surface_type: "UNDEFINED", mean: [145, 144, 140], surface: Surface::Concrete },
    StockMaterial { guid: "{6191d401-d0d3-41aa-96a5-10528980c6bb}", name: "Concrete_Tiles_01_Joints", surface_type: "UNDEFINED", mean: [85, 82, 79], surface: Surface::Concrete },
    StockMaterial { guid: "{b9ad82f4-a9ce-4bb9-8b55-b943dad27607}", name: "Dirt_Asphalt", surface_type: "UNDEFINED", mean: [126, 125, 124], surface: Surface::Asphalt },
    StockMaterial { guid: "{3e57c6a7-8a9e-403d-8aea-c393401e9986}", name: "Dirt_Concrete", surface_type: "UNDEFINED", mean: [0, 0, 0], surface: Surface::Concrete },
    StockMaterial { guid: "{17a1d8a1-aff5-47c9-8c4d-adbcc6d9a107}", name: "Runway_Asphalt_Joint", surface_type: "UNDEFINED", mean: [47, 47, 47], surface: Surface::Asphalt },
    StockMaterial { guid: "{6163793d-9f7d-4971-bb43-fa0a3440c8ba}", name: "Sealed_asphalt_joint", surface_type: "PAINT", mean: [24, 24, 24], surface: Surface::Asphalt },
    StockMaterial { guid: "{78082cbd-8f01-4e06-8804-995ec1759a97}", name: "Sealed_Asphalt_Joint002", surface_type: "UNDEFINED", mean: [24, 24, 24], surface: Surface::Asphalt },
    StockMaterial { guid: "{b544a5ad-e7e6-4789-a4f7-52696cece367}", name: "Cliff_Sandstone", surface_type: "UNDEFINED", mean: [128, 127, 118], surface: Surface::Dirt },
    StockMaterial { guid: "{2018ce12-3cb1-400c-bce5-c9f3aa142ade}", name: "Rock_Sandstone", surface_type: "ROCK", mean: [109, 79, 60], surface: Surface::Dirt },
    StockMaterial { guid: "{f3fa6e0d-3f7f-4fa5-88ba-e5ba440545fa}", name: "Sand_Dunes", surface_type: "SAND", mean: [142, 120, 92], surface: Surface::Dirt },
    StockMaterial { guid: "{cbb99ef9-6a15-4697-82e6-162cff668f13}", name: "Sand_Footsteps", surface_type: "SAND", mean: [127, 111, 89], surface: Surface::Dirt },
    StockMaterial { guid: "{9bb44124-5d3c-4487-8355-80655af1dd75}", name: "Sand_Slope", surface_type: "SAND", mean: [151, 125, 93], surface: Surface::Dirt },
    StockMaterial { guid: "{385efb3e-c159-4475-aac8-9d343efd4554}", name: "Scree_Granite", surface_type: "GRAVEL", mean: [99, 98, 99], surface: Surface::Gravel },
    StockMaterial { guid: "{0c36a92e-73bc-4a65-be16-feac9cb24e0b}", name: "Scree_Volcanic", surface_type: "GRAVEL", mean: [64, 52, 44], surface: Surface::Gravel },
    StockMaterial { guid: "{253c5a3c-ab4c-47d1-afde-6361e13286ad}", name: "Stones_Pebbles", surface_type: "GRAVEL", mean: [80, 76, 71], surface: Surface::Gravel },
    StockMaterial { guid: "{bd3a2fb2-4c57-4a76-b572-23b6bba9a76b}", name: "Stones_Rocks_Base", surface_type: "GRAVEL", mean: [83, 80, 76], surface: Surface::Gravel },
    StockMaterial { guid: "{9c42f6e8-f43b-4a65-a84a-cb6f50d7c6dc}", name: "Old_Far_Dirt", surface_type: "UNDEFINED", mean: [167, 148, 134], surface: Surface::Dirt },
    StockMaterial { guid: "{ecd60c96-35f2-403d-b986-cc813944ece7}", name: "Old_Far_Grass", surface_type: "UNDEFINED", mean: [70, 81, 49], surface: Surface::Grass },
    StockMaterial { guid: "{fd494dcf-7648-4a18-89f5-a9331a3c51bb}", name: "Old_Near_Asphalt", surface_type: "UNDEFINED", mean: [37, 36, 35], surface: Surface::Asphalt },
    StockMaterial { guid: "{c92c98c6-64f1-4a66-81fd-986f6b220e04}", name: "Old_Near_Grass", surface_type: "UNDEFINED", mean: [60, 82, 51], surface: Surface::Grass },
    StockMaterial { guid: "{2e0de83f-b79a-4435-905c-dcbbeac55c59}", name: "Runway_Asphalt", surface_type: "ASPHALT", mean: [95, 95, 95], surface: Surface::Asphalt },
    StockMaterial { guid: "{88055b21-bff8-47f1-bd62-b1ac0b9fd9c9}", name: "Runway_Bituminous", surface_type: "BITUMINOUS", mean: [54, 52, 50], surface: Surface::Asphalt },
    StockMaterial { guid: "{1f94370e-e0c7-4953-b3a2-de44313de070}", name: "Runway_Cement", surface_type: "CONCRETE", mean: [93, 94, 93], surface: Surface::Concrete },
    StockMaterial { guid: "{f2c70f6b-f40d-4020-bd8a-d22c9b097ff4}", name: "Runway_Gravel", surface_type: "GRAVEL", mean: [142, 143, 141], surface: Surface::Gravel },
    StockMaterial { guid: "{93edb139-c1ee-4987-a7c3-9169944a68d5}", name: "Runway_Macadam", surface_type: "MACADAM", mean: [114, 110, 105], surface: Surface::Asphalt },
    StockMaterial { guid: "{e8ab7ff2-9bff-4c9f-90a1-4aa718d8f2ec}", name: "Runway_Tarmac", surface_type: "TARMAC", mean: [72, 69, 68], surface: Surface::Asphalt },
    StockMaterial { guid: "{f622cb36-86ed-42c5-92ef-4043702c9d11}", name: "Square_Dirt", surface_type: "ASPHALT", mean: [123, 123, 123], surface: Surface::Dirt },
    StockMaterial { guid: "{b008c78f-e00d-4776-9afb-3842e7c0d02f}", name: "Taxi_Asphalt", surface_type: "ASPHALT", mean: [109, 108, 113], surface: Surface::Asphalt },
    StockMaterial { guid: "{b049af20-3e8a-4378-9277-a5f202dd8dfd}", name: "Taxi_Bitume", surface_type: "BITUMINOUS", mean: [89, 87, 88], surface: Surface::Asphalt },
    StockMaterial { guid: "{ede62181-4a88-49cd-ae2d-ea84f714391b}", name: "Taxi_Cement", surface_type: "CONCRETE", mean: [89, 87, 88], surface: Surface::Concrete },
    StockMaterial { guid: "{85d02b2b-08a1-452e-ab07-6d5ae7f52884}", name: "Taxi_Concrete", surface_type: "CONCRETE", mean: [144, 144, 141], surface: Surface::Concrete },
    StockMaterial { guid: "{68e0c436-a7d3-4d3e-8c7d-11e2a58623ce}", name: "Taxi_Dirt", surface_type: "ERASE_GRASS", mean: [162, 135, 106], surface: Surface::Dirt },
    StockMaterial { guid: "{fddd19db-8975-497c-896d-34467b444af6}", name: "Taxi_Grass", surface_type: "ERASE_GRASS", mean: [107, 110, 77], surface: Surface::Grass },
    StockMaterial { guid: "{66476e04-94ce-462c-95c3-12b9b850dab7}", name: "Taxi_Gravel", surface_type: "GRAVEL", mean: [139, 140, 139], surface: Surface::Gravel },
    StockMaterial { guid: "{0520c220-a7a8-4ab3-bd0d-80a6b70044eb}", name: "Taxi_Macadam", surface_type: "MACADAM", mean: [127, 125, 121], surface: Surface::Asphalt },
    StockMaterial { guid: "{833f3383-62d0-4bde-b78a-dd21a9562ec9}", name: "Taxi_Sand", surface_type: "SAND", mean: [218, 201, 167], surface: Surface::Dirt },
    StockMaterial { guid: "{65f03205-81df-476d-a579-6e3751daf09a}", name: "Taxi_Tarmac", surface_type: "TARMAC", mean: [106, 104, 103], surface: Surface::Asphalt },
];

/// The table by GUID, built on first use.
fn index() -> &'static HashMap<Guid, &'static StockMaterial> {
    static INDEX: OnceLock<HashMap<Guid, &'static StockMaterial>> = OnceLock::new();
    INDEX.get_or_init(|| {
        STOCK_MATERIALS
            .iter()
            .filter_map(|m| m.guid.parse::<Guid>().ok().map(|g| (g, m)))
            .collect()
    })
}

/// The class and the shade of the stock material `guid`, if the table has it:
/// its surface and the luma of its mean colour, the brightness a texture of
/// that material would give (`materials::brightness`).
pub fn lookup(guid: &Guid) -> Option<(Surface, u8)> {
    index().get(guid).map(|m| (m.surface, luma(m.mean)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::materials::{classify_ground, GroundClass, MaterialInfo};
    use std::collections::HashSet;

    fn guid_of(row: &StockMaterial) -> Guid {
        row.guid.parse().unwrap_or_else(|e| panic!("{}: {e}", row.name))
    }

    #[test]
    fn the_table_has_no_duplicate_guid() {
        assert!(STOCK_MATERIALS.len() > 100, "the table holds the stock pavement materials, got {}", STOCK_MATERIALS.len());
        let mut seen = HashSet::new();
        for row in STOCK_MATERIALS {
            assert!(seen.insert(guid_of(row)), "{} repeats a GUID", row.name);
        }
        assert_eq!(index().len(), STOCK_MATERIALS.len(), "every row is found by its GUID");
    }

    #[test]
    fn every_row_s_class_is_what_classify_ground_says_of_its_name_and_surface_type() {
        for row in STOCK_MATERIALS {
            let info = MaterialInfo {
                name: row.name.into(),
                surface_type: row.surface_type.into(),
                decal_texture: None,
                texture_path: None,
            };
            let class = classify_ground(&info);
            assert_ne!(class, GroundClass::Decal, "{} is a decal and belongs outside the table", row.name);
            assert_ne!(class, GroundClass::Unknown, "{} is unknown and belongs outside the table", row.name);
            assert_eq!(class, GroundClass::Pavement(row.surface), "{} ({})", row.name, row.surface_type);
        }
    }

    #[test]
    fn a_lookup_gives_the_row_s_class_and_the_luma_of_its_mean_colour() {
        for row in STOCK_MATERIALS {
            assert_eq!(lookup(&guid_of(row)), Some((row.surface, luma(row.mean))), "{}", row.name);
        }
        let asphalt: Guid = "{b008c78f-e00d-4776-9afb-3842e7c0d02f}".parse().unwrap();
        let concrete: Guid = "{85d02b2b-08a1-452e-ab07-6d5ae7f52884}".parse().unwrap();
        // Taxi_Asphalt, mean (109, 108, 113) and Taxi_Concrete, mean (144, 144, 141): the materials
        // of the taxi paths of Dubai, Doha, Stockholm Arlanda and Frankfurt.
        assert_eq!(lookup(&asphalt), Some((Surface::Asphalt, 109)));
        assert_eq!(lookup(&concrete), Some((Surface::Concrete, 144)));
        assert_eq!(lookup(&"{12345678-1234-1234-1234-123456789abc}".parse().unwrap()), None);
        assert_eq!(lookup(&Guid::NIL), None);
    }
}
