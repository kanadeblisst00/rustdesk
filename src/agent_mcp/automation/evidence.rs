use super::*;

pub(super) fn diff(before: &Value, after: &Value, mut public: Value) -> Value {
    let (Some(old), Some(new), Some(rows)) = (
        before["elements"].as_array(),
        after["elements"].as_array(),
        public.get_mut("elements").and_then(Value::as_array_mut),
    ) else {
        return public;
    };
    let mut previous: HashMap<_, _> = old
        .iter()
        .filter_map(|e| e["element_id"].as_str().map(|id| (id, e)))
        .collect();
    let mut added = Vec::new();
    let mut changed = Vec::new();
    let mut unchanged = 0;
    for (raw, node) in new.iter().zip(std::mem::take(rows)) {
        match raw["element_id"]
            .as_str()
            .and_then(|id| previous.remove(id))
        {
            None => added.push(node),
            Some(prior) if prior != raw => changed.push(node),
            _ => unchanged += 1,
        }
    }
    let incomplete = [before, after].iter().any(|tree| {
        tree["truncated"] == true || tree["unavailable_nodes"].as_u64().unwrap_or(0) > 0
    });
    let missing:Vec<_>=old.iter().filter(|e|e["element_id"].as_str().is_some_and(|id|previous.contains_key(id)))
        .map(|e|json!({"name":e["name"],"automation_id":e["automation_id"],"control_type":e["control_type"]})).collect();
    if let Some(fields) = public.as_object_mut() {
        fields.remove("elements");
    }
    public["format"] = json!("diff");
    public["added"] = Value::Array(added);
    public["changed"] = Value::Array(changed);
    public["unchanged_count"] = json!(unchanged);
    public["incomplete"] = json!(incomplete);
    public[if incomplete {
        "not_observed"
    } else {
        "removed"
    }] = Value::Array(missing);
    public
}

fn region(bounds: &Value, width: i32, height: i32, pad: i64) -> Result<Value, String> {
    let read = |key: &str| {
        bounds[key]
            .as_f64()
            .filter(|v| v.is_finite())
            .ok_or("Invalid UIA bounds")
    };
    let (x, y, w, h) = (read("x")?, read("y")?, read("width")?, read("height")?);
    let padding = pad.clamp(0, 512) as f64;
    let left = (x.floor() - padding).max(0.) as i64;
    let top = (y.floor() - padding).max(0.) as i64;
    let right = ((x + w).ceil() + padding).min(width as f64) as i64;
    let bottom = ((y + h).ceil() + padding).min(height as f64) as i64;
    if w <= 0. || h <= 0. || left >= right || top >= bottom {
        return Err("UIA target outside display".into());
    }
    Ok(json!({"x":left,"y":top,"width":right-left,"height":bottom-top}))
}

pub(super) fn crop(
    id: SessionID,
    s: &FlutterSession,
    state: &SessionState,
    display: usize,
    bounds: &Value,
    args: &Map<String, Value>,
) -> ToolResult {
    let crop = {
        let lc = s.lc.read().unwrap();
        let d = lc
            .peer_info
            .as_ref()
            .and_then(|p| p.displays.get(display))
            .ok_or("Unknown display")?;
        region(bounds, d.width, d.height, number(args, "crop_padding", 32))?
    };
    let options = json!({"display":display,"region":crop,"request_fresh_frame":true,"timeout_ms":number(args,"timeout_ms",3000).min(3000)});
    desktop::screenshot(id, s, state, options.as_object().ok_or("Invalid crop")?)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn changes_use_runtime_identity_but_only_expose_fresh_tokens() {
        let old = json!({"elements":[{"element_id":"first"},{"element_id":"second","value":"a"},{"element_id":"gone","name":"old"}]});
        let new = json!({"elements":[{"element_id":"first"},{"element_id":"second","value":"b"},{"element_id":"new"}]});
        let public = json!({"elements":[{"element_id":"1"},{"element_id":"2"},{"element_id":"3"}]});
        let result = diff(&old, &new, public.clone());
        assert_eq!(result["unchanged_count"], 1);
        assert_eq!(result["changed"][0]["element_id"], "2");
        assert_eq!(result["added"][0]["element_id"], "3");
        assert_eq!(result["removed"][0]["name"], "old");
        assert!(result.get("elements").is_none());
        assert!(!result.to_string().contains("gone"));
        let mut partial = new;
        partial["truncated"] = json!(true);
        let result = diff(&old, &partial, public);
        assert!(result.get("removed").is_none());
        assert_eq!(result["not_observed"][0]["name"], "old");
    }

    #[test]
    fn crop_rounds_out_and_clips_edges() {
        let b = json!({"x":3.5,"y":1,"width":12.8,"height":9});
        assert_eq!(
            region(&b, 100, 8, 2).unwrap(),
            json!({"x":1,"y":0,"width":18,"height":8})
        );
        assert!(region(&b, 1, 1, 0).is_err());
    }
}
