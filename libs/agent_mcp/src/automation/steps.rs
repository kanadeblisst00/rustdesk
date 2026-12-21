use serde_json::{json, Value};
use std::time::{Duration, Instant};

pub fn schema() -> Value {
    let selector = json!({"type":"string","minLength":1,"maxLength":4096});
    let variants:Vec<_>=["find_ui_element","click_text","set_ui_value","wait_uia","assert_ui"].iter().map(|name|{
        let mut properties=json!({"name":{"type":"string","enum":[name]},"text":selector,"automation_id":selector,
            "control_type":selector,"exact":{"type":"boolean"},"ignore_case":{"type":"boolean"}});
        let mut required=vec!["name"];
        if *name=="set_ui_value" {
            properties["value"]=json!({"type":"string","maxLength":16384});
            required.push("value");
        }
        if matches!(*name,"wait_uia"|"assert_ui") {
            properties["expected_value"]=json!({"type":"string","maxLength":1023});
            properties["expected_toggle_state"]=json!({"type":"string","enum":["Off","On","Indeterminate"]});
            properties["expected_enabled"]=json!({"type":"boolean"});
        }
        if *name=="wait_uia" {
            properties["timeout_ms"]=json!({"type":"integer","minimum":50,"maximum":5000});
        }
        json!({"type":"object","properties":properties,"additionalProperties":false,"required":required,
            "anyOf":[{"required":["text"]},{"required":["automation_id"]}]})
    }).collect();
    json!({"type":"array","minItems":1,"maxItems":16,"items":{"oneOf":variants}})
}

pub fn validate(batch: &Value) -> Result<(), String> {
    let steps = &batch["steps"];
    crate::catalog::validate(&schema(), steps, "steps")?;
    if batch
        .as_object()
        .map_or(true, |m| m.keys().any(|k| k != "steps" && k != "window"))
    {
        return Err("Invalid semantic batch".into());
    }
    if let Some(window) = batch.get("window") {
        super::validate_window(window)?;
    }
    for step in steps.as_array().ok_or("Missing UIA steps")? {
        if step.get("text").is_none() && step.get("automation_id").is_none() {
            return Err("Each step requires text or automation_id".into());
        }
        if step["value"].as_str().is_some_and(|s| s.contains('\0')) {
            return Err("Embedded NUL in UIA value".into());
        }
    }
    Ok(())
}

/// The provider rechecks the pinned window and resolves the target again before a mutation.
pub fn run(
    batch: &Value,
    mut request: impl FnMut(&Value, Instant) -> Result<Value, String>,
) -> Result<Value, String> {
    validate(batch)?;
    let end = Instant::now() + Duration::from_millis(6500);
    let mut completed = Vec::new();
    for (index, step) in batch["steps"]
        .as_array()
        .ok_or("Missing steps")?
        .iter()
        .enumerate()
    {
        let name = step["name"].as_str().ok_or("Missing step name")?;
        let mut dispatched = false;
        let result = (|| {
            let deadline = if name == "wait_uia" {
                end.min(
                    Instant::now()
                        + Duration::from_millis(step["timeout_ms"].as_u64().unwrap_or(1500)),
                )
            } else {
                end
            };
            let mut query = step.as_object().ok_or("Invalid step")?.clone();
            query.entry("exact").or_insert(json!(true));
            query.retain(|k, _| {
                matches!(
                    k.as_str(),
                    "text" | "automation_id" | "control_type" | "exact" | "ignore_case"
                )
            });
            let observation = json!({"operation":"tree","selector":query});
            loop {
                if Instant::now() >= deadline {
                    return Err("UIA step deadline expired".to_string());
                }
                let tree = request(&observation, deadline)?;
                if tree["truncated"] == true || tree["unavailable_nodes"].as_u64().unwrap_or(0) > 0
                {
                    return Err("Incomplete tree; cannot guarantee a unique target".into());
                }
                let found = super::find(
                    tree["elements"].as_array().ok_or("Missing controls")?,
                    &query,
                );
                if found.len() > 1 {
                    return Err("Ambiguous UIA target".into());
                }
                if let Some(target) = found.first() {
                    if target["password"] != false || target["offscreen"] != false {
                        return Err("Unsafe UIA target".into());
                    }
                    let matched = [
                        ("expected_value", "value"),
                        ("expected_enabled", "enabled"),
                        ("expected_toggle_state", "toggle_state"),
                    ]
                    .iter()
                    .all(|(key, field)| {
                        step.get(*key)
                            .map_or(true, |v| target.get(*field) == Some(v))
                    });
                    if Instant::now() >= deadline {
                        return Err("UIA step deadline expired".into());
                    }
                    if matched {
                        if matches!(name, "click_text" | "set_ui_value") {
                            if target["enabled"] != true {
                                return Err("UIA target disabled".into());
                            }
                            let has = |pattern: &str| {
                                target["patterns"]
                                    .as_array()
                                    .is_some_and(|p| p.iter().any(|v| v == pattern))
                            };
                            let operation = match name {
                                "set_ui_value" if has("Value") => "set_value",
                                "click_text" if has("Invoke") => "invoke",
                                "click_text" if has("Toggle") => "toggle",
                                _ => return Err(
                                    "No supported semantic pattern; inspect target individually"
                                        .into(),
                                ),
                            };
                            dispatched = true;
                            let reply = request(
                                &json!({"operation":operation,"element":target,"value":step["value"]}),
                                deadline,
                            )?;
                            if reply["acknowledged"] != true {
                                return Err("UIA action not acknowledged".into());
                            }
                            return Ok(
                                json!({"index":index,"name":name,"operation":operation,"acknowledged":true}),
                            );
                        }
                        return Ok(
                            json!({"index":index,"name":name,"matched":true,"automation_id":target["automation_id"],
                            "control_type":target["control_type"],"toggle_state":target["toggle_state"],"enabled":target["enabled"]}),
                        );
                    }
                }
                if name != "wait_uia" {
                    return Err("UIA target or expected state not found".into());
                }
                std::thread::sleep(
                    Duration::from_millis(75)
                        .min(deadline.saturating_duration_since(Instant::now())),
                );
            }
        })();
        match result {
            Ok(step) => completed.push(step),
            Err(error) => {
                return Ok(
                    json!({"completed":completed,"failed_index":index,"error":error,"outcome_unknown":dispatched,
                "task_success":null,"guidance":"Inspect the current UI. Never automatically replay a batch."}),
                )
            }
        }
    }
    Ok(json!({"completed":completed,"task_success":null}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preflight_then_stop_without_replay_or_secret_echo() {
        let click = json!({"name":"click_text","text":"OK"});
        let invalid = json!({"steps":[click,{"name":"set_ui_value","value":"never"}]});
        assert!(run(&invalid, |_, _| panic!("invalid batch executed")).is_err());
        let batch = json!({"steps":[click,click]});
        let target = json!({"name":"OK","patterns":["Invoke"],"enabled":true,"offscreen":false,"password":false});
        for tree in [
            json!({"elements":[target,target]}),
            json!({"elements":[target],"truncated":true}),
            json!({"elements":[{"name":"OK","password":true}]}),
        ] {
            let out = run(&batch, |r, _| {
                assert_eq!(r["operation"], "tree");
                Ok(tree.clone())
            })
            .unwrap();
            assert_eq!(out["failed_index"], 0);
        }
        let mut calls = 0;
        let out = run(&batch, |r, _| {
            if r["operation"] == "tree" {
                return Ok(json!({"elements":[target]}));
            }
            calls += 1;
            Err("timeout".into())
        })
        .unwrap();
        assert_eq!(calls, 1);
        assert_eq!(out["outcome_unknown"], true);
        let steps = json!({"steps":[{"name":"wait_uia","automation_id":"id","expected_value":"sample"},
            {"name":"assert_ui","automation_id":"id","expected_enabled":false},click]});
        let mut reads = 0;
        let out=run(&steps,|_,_|{
            reads+=1;
            if reads==1{return Ok(json!({"elements":[]}));}
            Ok(json!({"elements":[{"automation_id":"id","offscreen":false,"password":false,"value":"sample","enabled":true}]}))
        }).unwrap();
        assert_eq!(reads, 3);
        assert_eq!(out["failed_index"], 1);
        assert!(!out.to_string().contains("sample"));
    }
}
