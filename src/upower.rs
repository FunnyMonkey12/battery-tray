//! Every battery UPower knows: kernel power supplies (including the Steam
//! Controller while Steam is not running) and Bluetooth devices.

use crate::{Battery, Reading, steam};
use std::collections::HashMap;
use zbus::blocking::Connection;
use zbus::zvariant::{OwnedObjectPath, OwnedValue};

const SERVICE: &str = "org.freedesktop.UPower";
const DEVICE: &str = "org.freedesktop.UPower.Device";
const TYPE_LINE_POWER: u32 = 1;
const STATE_UNKNOWN: u32 = 0;
const STATE_CHARGING: u32 = 1;

fn prop<T: TryFrom<OwnedValue>>(props: &HashMap<String, OwnedValue>, name: &str) -> Option<T> {
    props.get(name)?.try_clone().ok()?.try_into().ok()
}

pub fn read(conn: &Connection) -> Result<Vec<Reading>, String> {
    let paths: Vec<OwnedObjectPath> = conn
        .call_method(Some(SERVICE), "/org/freedesktop/UPower", Some(SERVICE), "EnumerateDevices", &())
        .and_then(|m| m.body().deserialize())
        .map_err(|e| e.to_string())?;

    let mut readings = Vec::new();
    for path in paths {
        // A device can vanish between the two calls; then it is just skipped
        let Ok(reply) =
            conn.call_method(Some(SERVICE), &path, Some("org.freedesktop.DBus.Properties"), "GetAll", &(DEVICE,))
        else {
            continue;
        };
        let props = reply.body().deserialize().map_err(|e| e.to_string())?;
        readings.extend(parse(path.to_string(), &props));
    }
    Ok(readings)
}

fn parse(id: String, props: &HashMap<String, OwnedValue>) -> Option<Reading> {
    if prop::<u32>(props, "Type")? == TYPE_LINE_POWER || !prop::<bool>(props, "IsPresent")? {
        return None;
    }
    let state = prop::<u32>(props, "State")?;
    let native: String = prop(props, "NativePath").unwrap_or_default();
    let is_steam = native.starts_with("steam-");
    let model: String = prop(props, "Model").unwrap_or_default();
    let name = match model.trim() {
        "" if is_steam => steam::NAME.into(),
        "" => native,
        m => m.into(),
    };
    let percent = prop::<f64>(props, "Percentage")?.round().clamp(0.0, 100.0) as u8;
    // hid-steam claims 100 % with an unknown state until the first real report
    let battery = (!(is_steam && state == STATE_UNKNOWN))
        .then_some(Battery { percent, charging: state == STATE_CHARGING });
    Some(Reading { id, name, battery })
}

#[cfg(test)]
mod tests {
    use super::*;
    use zbus::zvariant::Value;

    fn device(native: &str, model: &str, kind: u32, state: u32) -> Option<Reading> {
        let props = [
            ("Type", Value::from(kind)),
            ("IsPresent", Value::from(true)),
            ("State", Value::from(state)),
            ("NativePath", Value::from(native)),
            ("Model", Value::from(model)),
            ("Percentage", Value::from(55.0)),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.try_into().unwrap()))
        .collect();
        parse("id".into(), &props)
    }

    #[test]
    fn devices() {
        let pad = device("steam-FXA1", "", 12, STATE_CHARGING).unwrap();
        assert_eq!(pad.name, "Steam Controller");
        assert_eq!(pad.battery, Some(Battery { percent: 55, charging: true }));
        assert_eq!(device("steam-FXA1", "", 12, STATE_UNKNOWN).unwrap().battery, None);

        let bluetooth = device("/org/bluez/hci0/dev_1", "Kopfhörer", 17, STATE_UNKNOWN).unwrap();
        assert_eq!(bluetooth.name, "Kopfhörer");
        assert_eq!(bluetooth.battery, Some(Battery { percent: 55, charging: false }));

        assert!(device("AC", "", TYPE_LINE_POWER, 0).is_none());
    }
}
