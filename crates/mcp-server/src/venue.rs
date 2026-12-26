//! The tools for the venue: interfaces, the lasers that hang on them and where
//! those stand, and a picture of it all.

use core_model::{
    Command, Effects, InterfaceConfig, InterfaceId, LaserId, MAX_SYNC_OFFSET_MS, PlacedLaser,
    Position, Project, ShapeId,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::tools::{Nothing, Step, Tool, effects_schema, read, shape, targets};

/// Field of an answer that holds a picture as PNG in Base64. The helper hands it
/// to the assistant as an image instead of text.
pub const PICTURE: &str = "picture_png";

/// Every interface has a thread of its own.
const MAX_INTERFACES: usize = 64;
const MAX_LASERS_AT_ONCE: usize = 200;
const WIDTH: std::ops::RangeInclusive<u32> = 200..=1600;
const HEIGHT: std::ops::RangeInclusive<u32> = 200..=1200;
const FIELD_OF_VIEW: std::ops::RangeInclusive<f32> = 5.0..=120.0;

/// One of the views that the app has buttons for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum View {
    #[default]
    Angled,
    Audience,
    Side,
    Top,
    Sky,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Camera {
    pub position: Position,
    pub look_at: Position,
    /// Degrees from the lower to the upper edge of the picture.
    #[serde(default = "usual_field_of_view")]
    pub field_of_view: f32,
}

fn usual_field_of_view() -> f32 {
    50.0
}

/// What some interfaces show in a picture.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Look {
    pub shape_id: ShapeId,
    /// `None`: all of them.
    pub interface_ids: Option<Vec<InterfaceId>>,
    #[serde(default)]
    pub effects: Effects,
}

/// A picture of the venue that is to be drawn.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Picture {
    #[serde(default)]
    pub view: View,
    /// Counts instead of `view`.
    pub camera: Option<Camera>,
    /// `None`: what the interfaces show at the moment.
    pub looks: Option<Vec<Look>>,
    /// Moment of the looks, for effects that move.
    #[serde(default)]
    pub beat: f64,
    /// Floor, housings and names, not only the light.
    #[serde(default = "yes")]
    pub labels: bool,
    #[serde(default = "usual_width")]
    pub width: u32,
    #[serde(default = "usual_height")]
    pub height: u32,
}

fn yes() -> bool {
    true
}

fn usual_width() -> u32 {
    960
}

fn usual_height() -> u32 {
    600
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewInterface {
    name: Option<String>,
    sync_offset_ms: Option<f32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChangedInterface {
    interface_id: InterfaceId,
    name: Option<String>,
    sync_offset_ms: Option<f32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OfInterface {
    interface_id: InterfaceId,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OfLaser {
    laser_id: LaserId,
}

/// Tells `null` from a field that is left out.
fn given<'de, D, T>(value: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(value).map(Some)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChangedLaser {
    laser_id: Option<LaserId>,
    name: Option<String>,
    #[serde(default, deserialize_with = "given")]
    interface_id: Option<Option<InterfaceId>>,
    position: Option<Position>,
    aim_at: Option<Position>,
    pan: Option<f32>,
    tilt: Option<f32>,
    roll: Option<f32>,
    power_w: Option<f32>,
    spread: Option<f32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChangedLasers {
    lasers: Vec<ChangedLaser>,
}

fn object(properties: Value, required: &[&str]) -> Value {
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false,
    })
}

fn id(what: &str) -> Value {
    json!({"type": "string", "format": "uuid", "description": what})
}

fn position_schema(what: &str) -> Value {
    json!({
        "type": "object",
        "description": what,
        "properties": {
            "x": {"type": "number", "description": "To the audience's right"},
            "y": {"type": "number", "description": "Up"},
            "z": {"type": "number", "description": "Towards the audience"},
        },
        "required": ["x", "y", "z"],
        "additionalProperties": false,
    })
}

fn laser_schema() -> Value {
    object(
        json!({
            "laser_id": id("From list_lasers. Without this a new laser is placed."),
            "name": {"type": "string"},
            "interface_id": {
                "type": ["string", "null"],
                "format": "uuid",
                "description": "What it shows, from list_interfaces. Null: nothing.",
            },
            "position": position_schema("Metres from the middle of the stage floor."),
            "aim_at": position_schema(
                "Turns the laser so that the middle of its picture hits this place, instead of \
                 pan and tilt. The laser does not follow the place later."
            ),
            "pan": {
                "type": "number",
                "minimum": -180,
                "maximum": 180,
                "description": "Degrees to the audience's right. 0 points at the audience, 180 away from it.",
            },
            "tilt": {
                "type": "number",
                "minimum": -90,
                "maximum": 90,
                "description": "Degrees upwards; negative points down.",
            },
            "roll": {
                "type": "number",
                "minimum": -180,
                "maximum": 180,
                "description": "Degrees around the beam, counter-clockwise as seen by the audience. \
                    90 makes a flat fan upright.",
            },
            "power_w": {
                "type": "number",
                "minimum": PlacedLaser::MIN_POWER_W,
                "maximum": PlacedLaser::MAX_POWER_W,
                "description": "How bright it looks next to the others.",
            },
            "spread": {
                "type": "number",
                "minimum": PlacedLaser::MIN_SPREAD,
                "maximum": PlacedLaser::MAX_SPREAD,
                "description": "Degrees between the outermost beams.",
            },
        }),
        &[],
    )
}

pub(crate) fn tools() -> Vec<Tool> {
    let tool = |name, description, schema, read_only| Tool {
        name,
        description,
        schema,
        read_only,
    };
    let sync = json!({
        "type": "number",
        "minimum": -MAX_SYNC_OFFSET_MS,
        "maximum": MAX_SYNC_OFFSET_MS,
        "description": "Positive: this interface fires later.",
    });
    vec![
        tool(
            "list_interfaces",
            "The laser interfaces of this show, and which lasers hang on them.",
            object(json!({}), &[]),
            true,
        ),
        tool(
            "add_interface",
            "Adds a laser interface. Each has laser cues of its own, so lasers that are to show \
             different things need different interfaces. The new one is simulated; only the user \
             can connect hardware and change safety settings. Cues for all interfaces run on it, too.",
            object(
                json!({"name": {"type": "string"}, "sync_offset_ms": sync}),
                &[],
            ),
            false,
        ),
        tool(
            "update_interface",
            "Changes the name or the timing of an interface. Whatever is left out stays as it is.",
            object(
                json!({
                    "interface_id": id("From list_interfaces"),
                    "name": {"type": "string"},
                    "sync_offset_ms": sync,
                }),
                &["interface_id"],
            ),
            false,
        ),
        tool(
            "remove_interface",
            "Removes an interface with its settings. Its lasers stay where they are and are dark.",
            object(
                json!({"interface_id": id("From list_interfaces")}),
                &["interface_id"],
            ),
            false,
        ),
        tool(
            "list_lasers",
            "The lasers as they stand at the venue, for the 3D view. Each shows what its interface \
             sends; several can share one. Also the zones in the room that no beam may cross: boxes \
             with position as the middle of their underside. Only the user can change those.",
            object(json!({}), &[]),
            true,
        ),
        tool(
            "place_laser",
            "Places a laser in the 3D view or moves, turns or changes one. Whatever is left out \
             stays as it is. If there are room_zones, place, angles and spread also decide what the \
             interface keeps dark; while the lasers are armed this is refused then.",
            laser_schema(),
            false,
        ),
        tool(
            "place_lasers",
            "Like place_laser for several lasers at once, new ones and present ones. If one of \
             them is wrong, none is changed. The user can undo it in one step.",
            object(
                json!({"lasers": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": MAX_LASERS_AT_ONCE,
                    "items": laser_schema(),
                }}),
                &["lasers"],
            ),
            false,
        ),
        tool(
            "remove_laser",
            "Takes a laser out of the 3D view.",
            object(json!({"laser_id": id("From list_lasers")}), &["laser_id"]),
            false,
        ),
        tool(
            "view_scene",
            "A picture of the 3D view with all lasers and their beams, to look at and to compare \
             with a photo. With looks it shows chosen shapes, without sending them to the lasers; \
             otherwise what the interfaces show right now, which is often nothing. Also tells \
             where in the picture each laser is.",
            object(
                json!({
                    "view": {
                        "enum": ["angled", "audience", "side", "top", "sky"],
                        "description": "Without this and camera: angled. Sky looks up from the audience.",
                    },
                    "camera": {
                        "type": "object",
                        "description": "A view of your own instead, such as the one of a photo.",
                        "properties": {
                            "position": position_schema(
                                "Metres from the middle of the stage floor, not below the floor. \
                                 The audience stands at positive z."
                            ),
                            "look_at": position_schema("The middle of the picture."),
                            "field_of_view": {
                                "type": "number",
                                "minimum": FIELD_OF_VIEW.start(),
                                "maximum": FIELD_OF_VIEW.end(),
                                "description": "Degrees from the lower to the upper edge. Without this 50.",
                            },
                        },
                        "required": ["position", "look_at"],
                        "additionalProperties": false,
                    },
                    "looks": {
                        "type": "array",
                        "description": "What the interfaces show in this picture. All others are dark.",
                        "items": object(
                            json!({
                                "shape_id": id("From list_shapes"),
                                "interface_ids": {
                                    "type": "array",
                                    "items": {"type": "string", "format": "uuid"},
                                    "description": "Without this: all of them.",
                                },
                                "effects": effects_schema(),
                            }),
                            &["shape_id"],
                        ),
                    },
                    "beat": {
                        "type": "number",
                        "description": "Moment of the looks in beats, for effects that move.",
                    },
                    "labels": {
                        "type": "boolean",
                        "description": "Without this true. False shows only the light, without floor, housings and names.",
                    },
                    "width": {"type": "integer", "minimum": WIDTH.start(), "maximum": WIDTH.end()},
                    "height": {"type": "integer", "minimum": HEIGHT.start(), "maximum": HEIGHT.end()},
                }),
                &[],
            ),
            true,
        ),
    ]
}

/// `None` if it is none of these tools.
pub(crate) fn plan(
    project: &Project,
    tool: &str,
    arguments: Value,
) -> Option<Result<Step, String>> {
    Some(match tool {
        "list_interfaces" => list_interfaces(project, arguments),
        "add_interface" => add_interface(project, arguments),
        "update_interface" => update_interface(project, arguments),
        "remove_interface" => remove_interface(project, arguments),
        "list_lasers" => read(arguments).map(|Nothing {}| {
            let lasers: Vec<_> = project.lasers.values().collect();
            let zones: Vec<_> = project.room_zones.values().collect();
            Step::Answer(json!({"lasers": lasers, "room_zones": zones}))
        }),
        "place_laser" => place_laser(project, arguments),
        "place_lasers" => place_lasers(project, arguments),
        "remove_laser" => remove_laser(project, arguments),
        "view_scene" => picture(project, arguments).map(Step::Picture),
        _ => return None,
    })
}

fn interface(project: &Project, id: InterfaceId) -> Result<&InterfaceConfig, String> {
    let interface = project.interfaces.get(&id);
    interface.ok_or_else(|| "no interface with this id, see list_interfaces".into())
}

fn interface_line(project: &Project, interface: &InterfaceConfig) -> Value {
    let lasers = project.lasers.values();
    let lasers = lasers.filter(|l| l.interface == Some(interface.id));
    json!({
        "id": interface.id,
        "name": interface.name,
        "driver": interface.driver.id,
        "sync_offset_ms": interface.sync_offset_ms,
        "laser_ids": lasers.map(|l| l.id).collect::<Vec<_>>(),
    })
}

fn list_interfaces(project: &Project, arguments: Value) -> Result<Step, String> {
    let Nothing {} = read(arguments)?;
    let interfaces = project.interfaces.values();
    let lines = interfaces.map(|i| interface_line(project, i));
    Ok(Step::Answer(
        json!({"interfaces": lines.collect::<Vec<_>>()}),
    ))
}

fn clean_name(given: &str) -> Result<String, String> {
    match given.trim() {
        "" => Err("name is empty".into()),
        name => Ok(name.into()),
    }
}

fn put_interface(project: &Project, interface: InterfaceConfig) -> Step {
    let answer = json!({"interface": interface_line(project, &interface)});
    Step::Edit(Command::PutInterface(interface), answer)
}

fn add_interface(project: &Project, arguments: Value) -> Result<Step, String> {
    let new: NewInterface = read(arguments)?;
    if project.interfaces.len() >= MAX_INTERFACES {
        return Err(format!("there are already {MAX_INTERFACES} interfaces"));
    }
    let name = match new.name {
        Some(name) => clean_name(&name)?,
        None => project.free_interface_name(),
    };
    let mut interface = InterfaceConfig::new(name);
    interface.sync_offset_ms = new.sync_offset_ms.unwrap_or_default();
    Ok(put_interface(project, interface))
}

fn update_interface(project: &Project, arguments: Value) -> Result<Step, String> {
    let change: ChangedInterface = read(arguments)?;
    let mut changed = interface(project, change.interface_id)?.clone();
    if let Some(name) = change.name {
        changed.name = clean_name(&name)?;
    }
    changed.sync_offset_ms = change.sync_offset_ms.unwrap_or(changed.sync_offset_ms);
    Ok(put_interface(project, changed))
}

fn remove_interface(project: &Project, arguments: Value) -> Result<Step, String> {
    let OfInterface { interface_id } = read(arguments)?;
    interface(project, interface_id)?;
    let answer = json!({"removed": interface_id});
    Ok(Step::Edit(Command::RemoveInterface(interface_id), answer))
}

fn laser(project: &Project, id: LaserId) -> Result<&PlacedLaser, String> {
    let laser = project.lasers.get(&id);
    laser.ok_or_else(|| "no laser with this id, see list_lasers".into())
}

fn remove_laser(project: &Project, arguments: Value) -> Result<Step, String> {
    let OfLaser { laser_id } = read(arguments)?;
    laser(project, laser_id)?;
    let answer = json!({"removed": laser_id});
    Ok(Step::Edit(Command::RemoveLaser(laser_id), answer))
}

fn place_laser(project: &Project, arguments: Value) -> Result<Step, String> {
    let placed = changed_laser(project, read(arguments)?)?;
    let answer = json!({"laser": placed});
    Ok(Step::Edit(Command::PutLaser(placed), answer))
}

fn place_lasers(project: &Project, arguments: Value) -> Result<Step, String> {
    let ChangedLasers { lasers } = read(arguments)?;
    if lasers.is_empty() || lasers.len() > MAX_LASERS_AT_ONCE {
        return Err(format!("lasers takes 1 to {MAX_LASERS_AT_ONCE} of them"));
    }
    let mut placed: Vec<PlacedLaser> = Vec::new();
    for (i, change) in lasers.into_iter().enumerate() {
        // Counted from 0, like any index in JSON.
        let wrong = |why: String| format!("lasers[{i}]: {why}, nothing was changed");
        let laser = changed_laser(project, change).map_err(wrong)?;
        if placed.iter().any(|l| l.id == laser.id) {
            return Err(wrong("this laser is already in the list".into()));
        }
        placed.push(laser);
    }
    let answer = json!({"lasers": placed});
    let commands = placed.into_iter().map(Command::PutLaser).collect();
    Ok(Step::Edit(Command::Batch(commands), answer))
}

fn changed_laser(project: &Project, change: ChangedLaser) -> Result<PlacedLaser, String> {
    let mut placed = match change.laser_id {
        Some(id) => laser(project, id)?.clone(),
        None => PlacedLaser::new("Laser", None),
    };
    if let Some(id) = change.interface_id {
        if let Some(id) = id {
            interface(project, id)?;
        }
        placed.interface = id;
    }
    placed.name = change.name.unwrap_or(placed.name);
    placed.position = change.position.unwrap_or(placed.position);
    if let Some(place) = change.aim_at {
        if change.pan.is_some() || change.tilt.is_some() {
            return Err("give either aim_at or pan and tilt".into());
        }
        let aimed = placed.aim_at(place);
        aimed.map_err(|_| "aim_at is where the laser itself stands")?;
    }
    for (value, new) in [
        (&mut placed.pan, change.pan),
        (&mut placed.tilt, change.tilt),
        (&mut placed.roll, change.roll),
        (&mut placed.power_w, change.power_w),
        (&mut placed.spread, change.spread),
    ] {
        *value = new.unwrap_or(*value);
    }
    placed.validate().map_err(|e| e.to_string())?;
    Ok(placed)
}

fn picture(project: &Project, arguments: Value) -> Result<Picture, String> {
    let picture: Picture = read(arguments)?;
    if !WIDTH.contains(&picture.width) || !HEIGHT.contains(&picture.height) {
        return Err(format!(
            "width goes from {} to {}, height from {} to {}",
            WIDTH.start(),
            WIDTH.end(),
            HEIGHT.start(),
            HEIGHT.end()
        ));
    }
    if !picture.beat.is_finite() {
        return Err("beat is not a number".into());
    }
    for look in picture.looks.iter().flatten() {
        shape(project, look.shape_id)?;
        targets(project, look.interface_ids.clone())?;
        look.effects.validate().map_err(|e| e.to_string())?;
    }
    if let Some(camera) = &picture.camera {
        let Camera {
            position: p,
            look_at: to,
            field_of_view,
        } = camera;
        // Written so that anything that is not a number fails, too.
        let near = |v: f32| v.abs() <= 2.0 * PlacedLaser::MAX_DISTANCE_M;
        if ![p.x, p.y, p.z, to.x, to.y, to.z].into_iter().all(near) {
            return Err("the camera is more than 400 m away".into());
        }
        if p.y < 0.0 {
            return Err("the camera is below the floor".into());
        }
        if (to.x - p.x).hypot(to.y - p.y).hypot(to.z - p.z) < 0.01 {
            return Err("the camera looks at the place where it stands".into());
        }
        if !FIELD_OF_VIEW.contains(field_of_view) {
            return Err("field_of_view goes from 5 to 120 degrees".into());
        }
    }
    Ok(picture)
}

#[cfg(test)]
mod tests {
    use core_model::SongId;

    use super::*;
    use crate::tools::tests::{call, project};

    #[test]
    fn interfaces_are_added_changed_and_removed() {
        let mut h = project();
        let added = call(&mut h, "add_interface", json!({"name": " Rechts "})).unwrap();
        let id = added["interface"]["id"].clone();
        assert_eq!(added["interface"]["name"], "Rechts");
        assert_eq!(added["interface"]["driver"], "simulated");
        call(&mut h, "add_interface", json!({})).unwrap();
        assert_eq!(h.project().interfaces.len(), 3);

        // What the user has set for the safety stays.
        let key = serde_json::from_value::<InterfaceId>(id.clone()).unwrap();
        let mut limited = h.project().interfaces[&key].clone();
        limited.safety.max_intensity = 0.3;
        h.execute(Command::PutInterface(limited)).unwrap();
        let change = json!({"interface_id": id, "sync_offset_ms": -20});
        call(&mut h, "update_interface", change).unwrap();
        let changed = &h.project().interfaces[&key];
        assert_eq!(changed.sync_offset_ms, -20.0);
        assert_eq!(changed.name, "Rechts");
        assert_eq!(changed.safety.max_intensity, 0.3);

        call(&mut h, "place_laser", json!({"interface_id": id})).unwrap();
        let all = call(&mut h, "list_interfaces", json!({})).unwrap();
        let all = all["interfaces"].as_array().unwrap();
        let line = all.iter().find(|i| i["id"] == id).unwrap();
        assert_eq!(line["laser_ids"].as_array().unwrap().len(), 1);

        for (tool, wrong) in [
            ("add_interface", json!({"name": " "})),
            ("add_interface", json!({"sync_offset_ms": 900})),
            // Neither hardware nor safety is up to the assistant.
            ("add_interface", json!({"driver": "x"})),
            (
                "update_interface",
                json!({"interface_id": id, "safety": {}}),
            ),
            ("update_interface", json!({"interface_id": SongId::new()})),
            ("remove_interface", json!({"interface_id": SongId::new()})),
        ] {
            assert!(call(&mut h, tool, wrong.clone()).is_err(), "{tool} {wrong}");
        }
        call(&mut h, "remove_interface", json!({"interface_id": id})).unwrap();
        assert_eq!(h.project().interfaces.len(), 2);
        assert_eq!(h.project().lasers.len(), 1);
        assert!(h.undo() && h.project().interfaces.contains_key(&key));
    }

    #[test]
    fn lasers_are_placed_and_moved() {
        let mut h = project();
        let interface = *h.project().interfaces.keys().next().unwrap();
        let new = json!({"name": "Links", "interface_id": interface, "power_w": 10});
        let placed = call(&mut h, "place_laser", new).unwrap();
        let id = placed["laser"]["id"].clone();
        let position = json!({"x": -4, "y": 3, "z": 0});
        let moved = json!({"laser_id": id, "position": position, "pan": 15});
        call(&mut h, "place_laser", moved).unwrap();
        let all = call(&mut h, "list_lasers", json!({})).unwrap();
        let laser = &all["lasers"][0];
        assert_eq!(laser["position"]["x"], -4.0);
        assert_eq!(laser["power_w"], 10.0);
        assert_eq!(laser["interface"], json!(interface), "stays as it is");
        let off = json!({"laser_id": id, "interface_id": null});
        let off = call(&mut h, "place_laser", off).unwrap();
        assert_eq!(off["laser"]["interface"], Value::Null);
        for wrong in [
            json!({"interface_id": SongId::new()}),
            json!({"laser_id": SongId::new()}),
            json!({"tilt": 100}),
            json!({"position": {"x": 1, "y": 2, "z": 3}, "aim_at": {"x": 1, "y": 2, "z": 3}}),
            json!({"pan": 10, "aim_at": {"x": 0, "y": 0, "z": 9}}),
        ] {
            assert!(call(&mut h, "place_laser", wrong).is_err());
        }
        call(&mut h, "remove_laser", json!({"laser_id": id})).unwrap();
        assert!(h.project().lasers.is_empty());
    }

    #[test]
    fn zones_in_the_room_can_be_seen_but_not_changed() {
        let mut h = project();
        let zone = core_model::RoomZone::new("Publikum");
        h.execute(Command::PutRoomZone(zone)).unwrap();
        let all = call(&mut h, "list_lasers", json!({})).unwrap();
        assert_eq!(all["room_zones"][0]["name"], "Publikum");
        assert!(tools().iter().all(|tool| !tool.name.contains("zone")));
    }

    #[test]
    fn several_lasers_are_placed_in_one_step_or_not_at_all() {
        let mut h = project();
        let at = |x: i32| json!({"x": x, "y": 5, "z": 0});
        let lasers: Vec<_> = (-2..=2)
            .map(|x| json!({"position": at(x), "aim_at": {"x": x, "y": 0, "z": 5}}))
            .collect();
        let placed = call(&mut h, "place_lasers", json!({"lasers": lasers})).unwrap();
        assert_eq!(h.project().lasers.len(), 5);
        for laser in h.project().lasers.values() {
            assert!((laser.tilt + 45.0).abs() < 1e-3 && laser.pan.abs() < 1e-3);
        }
        let id = &placed["lasers"][0]["id"];
        for (wrong, reason) in [
            (
                json!([{"name": "neu"}, {"laser_id": id, "tilt": 100}]),
                "lasers[1]",
            ),
            (json!([{"laser_id": id}, {"laser_id": id}]), "already"),
            (json!([]), "1 to"),
        ] {
            let error = call(&mut h, "place_lasers", json!({"lasers": wrong})).unwrap_err();
            assert!(error.contains(reason), "{error}");
        }
        assert_eq!(h.project().lasers.len(), 5);
        assert!(h.undo());
        assert!(h.project().lasers.is_empty(), "one undo step");
    }

    #[test]
    fn pictures_are_checked_before_they_are_drawn() {
        let h = project();
        let plan = |arguments| super::plan(h.project(), "view_scene", arguments).unwrap();
        let Ok(Step::Picture(usual)) = plan(json!({})) else {
            panic!("no picture");
        };
        assert_eq!((usual.view, usual.labels), (View::Angled, true));
        let origin = json!({"x": 0, "y": 0, "z": 0});
        let shape = h.project().shapes.keys().next().unwrap();
        let good = json!({
            "camera": {"position": {"x": 0, "y": 2, "z": 20}, "look_at": origin},
            "looks": [{"shape_id": shape}],
        });
        assert!(plan(good).is_ok());
        for wrong in [
            json!({"view": "below"}),
            json!({"width": 100_000}),
            json!({"looks": [{"shape_id": SongId::new()}]}),
            json!({"looks": [{"shape_id": shape, "interface_ids": [SongId::new()]}]}),
            json!({"camera": {"position": origin, "look_at": origin}}),
            json!({"camera": {"position": {"x": 0, "y": -1, "z": 9}, "look_at": origin}}),
            json!({"camera": {"position": {"x": 0, "y": 1, "z": 9}, "look_at": origin,
                              "field_of_view": 180}}),
        ] {
            assert!(plan(wrong.clone()).is_err(), "{wrong}");
        }
    }
}
