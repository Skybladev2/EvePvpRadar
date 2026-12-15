use serde::{Deserialize, Serialize};

pub type Vec3 = [f64; 3];

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Stargate {
    pub id: i32,
    pub position: Vec3,
    #[serde(rename = "destination")]
    pub destination_stargate_id: i32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct System {
    pub system_id: i32,
    pub system_name: String,
    #[serde(default)]
    pub stargates: Vec<Stargate>,
    pub security: f64,
    #[serde(default)]
    pub region_id: i32,
}

impl System {
    pub fn adjacent_system_ids(&self, systems: &[System]) -> Vec<i32> {
        let mut out = Vec::with_capacity(self.stargates.len());
        for sg in &self.stargates {
            for sys in systems {
                for other in &sys.stargates {
                    if sg.destination_stargate_id == other.id {
                        out.push(sys.system_id);
                    }
                }
            }
        }
        out
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct StargateInfo {
    pub stargate_id: i32,
    pub destination_system_id: i32,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub destination_system_name: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ZKillboardKill {
    #[serde(default)]
    pub killmail_id: i32,
    #[serde(default)]
    pub zkb: ZKillboardKillInfo,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ZKillboardKillInfo {
    #[serde(rename = "locationID", default)]
    pub location_id: i32,
    #[serde(default)]
    pub hash: String,
    #[serde(rename = "fittedValue", default)]
    pub fitted_value: f64,
    #[serde(rename = "droppedValue", default)]
    pub dropped_value: f64,
    #[serde(rename = "destroyedValue", default)]
    pub destroyed_value: f64,
    #[serde(rename = "totalValue", default)]
    pub total_value: f64,
    #[serde(default)]
    pub points: i32,
    #[serde(default)]
    pub npc: bool,
    #[serde(default)]
    pub solo: bool,
    #[serde(rename = "awox", default)]
    pub awox: bool,
    #[serde(default)]
    pub labels: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ESIPosition {
    #[serde(default)]
    pub x: f64,
    #[serde(default)]
    pub y: f64,
    #[serde(default)]
    pub z: f64,
}

impl ESIPosition {
    pub fn as_vec3(&self) -> Vec3 {
        [self.x, self.y, self.z]
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ESIVictim {
    #[serde(default)]
    pub character_id: i32,
    #[serde(default)]
    pub corporation_id: i32,
    #[serde(default)]
    pub alliance_id: i32,
    #[serde(default)]
    pub faction_id: i32,
    #[serde(default)]
    pub damage_taken: i32,
    #[serde(default)]
    pub ship_type_id: i32,
    #[serde(default)]
    pub position: Option<ESIPosition>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ESIAttacker {
    #[serde(default)]
    pub character_id: i32,
    #[serde(default)]
    pub corporation_id: i32,
    #[serde(default)]
    pub alliance_id: i32,
    #[serde(default)]
    pub faction_id: i32,
    #[serde(default)]
    pub security_status: f64,
    #[serde(default)]
    pub damage_done: i32,
    #[serde(default)]
    pub final_blow: bool,
    #[serde(default)]
    pub weapon_type_id: i32,
    #[serde(default)]
    pub ship_type_id: i32,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct CachedKillmail {
    pub killmail_id: i32,
    pub killmail_time: String,
    #[serde(default)]
    pub victim: ESIVictim,
    #[serde(default)]
    pub attackers: Vec<ESIAttacker>,
    #[serde(default)]
    pub zkb: ZKillboardKill,
    #[serde(default)]
    pub solar_system_id: i32,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub kill_location: Option<Vec3>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub min_distance_to_stargate: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub stargate_info: Option<StargateInfo>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub min_distance_to_station: Option<f64>,
    #[serde(skip)]
    pub highsec_visible_for: String,
}

impl CachedKillmail {
    pub fn zkb_info(&self) -> &ZKillboardKillInfo {
        &self.zkb.zkb
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct EveScoutSystem {
    pub system_id: i32,
    pub system_name: String,
    #[serde(default)]
    pub region_id: i32,
    #[serde(default)]
    pub region_name: String,
    #[serde(default)]
    pub system_class: String,
    #[serde(default)]
    pub security_status: f64,
    #[serde(default)]
    pub jove_observatory: bool,
}

#[derive(Clone, Debug, Default)]
pub struct SystemInRange {
    pub system_id: i32,
    pub name: String,
    pub dist: i32,
    pub security: f64,
    pub via_thera: bool,
    pub thera_dist: i32,
    pub thera_info: String,
    pub thera_inbound_signature: String,
    pub thera_outbound_signature: String,
    pub max_ship_size: String,
    pub route: Vec<EveScoutSystem>,
    pub recent_kills: Vec<CachedKillmail>,
    pub highsec_kills: Vec<CachedKillmail>,
    pub trade_hub: String,
    pub weight: f64,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct TradeHub {
    pub name: String,
    pub system_id: i32,
    #[serde(default)]
    pub region: String,
    #[serde(default)]
    pub r#type: String,
    #[serde(default)]
    pub station_name: String,
    #[serde(default)]
    pub station_id: i32,
}

#[derive(Clone, Debug, Default)]
pub struct JumpCloneStation {
    pub name: String,
    pub station_id: i32,
    pub system_id: i32,
    pub system_name: String,
}

#[derive(Clone, Debug, Default)]
pub struct StationSde {
    pub station_id: i32,
    pub name: String,
    pub system_id: i32,
    pub position: Vec3,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ItemGroup {
    #[serde(rename = "groupID")]
    pub group_id: i32,
    #[serde(rename = "categoryID", default)]
    pub category_id: i32,
    #[serde(default)]
    pub name: std::collections::HashMap<String, String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ItemType {
    #[serde(rename = "typeID")]
    pub type_id: i32,
    #[serde(rename = "groupID", default)]
    pub group_id: i32,
    #[serde(default)]
    pub name: std::collections::HashMap<String, String>,
    #[serde(default)]
    pub description: std::collections::HashMap<String, String>,
}
