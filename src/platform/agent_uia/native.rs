use super::desktop;
use rustdesk_agent_mcp::automation::{self, MAX_NODES};
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};
use windows::{
    core::{Result as ComResult, BSTR},
    Win32::{
        Foundation::HWND,
        System::{Com::*, Ole::*},
        UI::{Accessibility::*, HiDpi::*},
    },
};

const NAME: &str = "Windows UI Automation (Rust COM)";
const PATTERNS: &[(UIA_PATTERN_ID, &str)] = &[
    (UIA_InvokePatternId, "Invoke"),
    (UIA_TogglePatternId, "Toggle"),
    (UIA_ValuePatternId, "Value"),
    (UIA_ExpandCollapsePatternId, "ExpandCollapse"),
    (UIA_SelectionPatternId, "Selection"),
    (UIA_SelectionItemPatternId, "SelectionItem"),
    (UIA_TextPatternId, "Text"),
    (UIA_RangeValuePatternId, "RangeValue"),
    (UIA_ScrollPatternId, "Scroll"),
    (UIA_ScrollItemPatternId, "ScrollItem"),
    (UIA_WindowPatternId, "Window"),
    (UIA_GridPatternId, "Grid"),
    (UIA_GridItemPatternId, "GridItem"),
    (UIA_TablePatternId, "Table"),
    (UIA_TableItemPatternId, "TableItem"),
    (UIA_DockPatternId, "Dock"),
    (UIA_MultipleViewPatternId, "MultipleView"),
    (UIA_TransformPatternId, "Transform"),
    (UIA_LegacyIAccessiblePatternId, "LegacyIAccessible"),
    (UIA_ItemContainerPatternId, "ItemContainer"),
    (UIA_VirtualizedItemPatternId, "VirtualizedItem"),
    (UIA_SynchronizedInputPatternId, "SynchronizedInput"),
];

fn control_type(id: UIA_CONTROLTYPE_ID) -> &'static str {
    // UIA's standard IDs are contiguous from UIA_ButtonControlTypeId through UIA_AppBarControlTypeId.
    const TYPES: &[&str] = &[
        "Button",
        "Calendar",
        "CheckBox",
        "ComboBox",
        "Edit",
        "Hyperlink",
        "Image",
        "ListItem",
        "List",
        "Menu",
        "MenuBar",
        "MenuItem",
        "ProgressBar",
        "RadioButton",
        "ScrollBar",
        "Slider",
        "Spinner",
        "StatusBar",
        "Tab",
        "TabItem",
        "Text",
        "ToolBar",
        "ToolTip",
        "Tree",
        "TreeItem",
        "Custom",
        "Group",
        "Thumb",
        "DataGrid",
        "DataItem",
        "Document",
        "SplitButton",
        "Window",
        "Pane",
        "Header",
        "HeaderItem",
        "Table",
        "TitleBar",
        "Separator",
        "SemanticZoom",
        "AppBar",
    ];
    TYPES
        .get(id.0.wrapping_sub(UIA_ButtonControlTypeId.0) as usize)
        .copied()
        .unwrap_or("Unknown")
}

struct RuntimeId(*mut SAFEARRAY);
impl Drop for RuntimeId {
    fn drop(&mut self) {
        if let Err(e) = unsafe { SafeArrayDestroy(self.0) } {
            hbb_common::log::warn!("Release UIA runtime ID: {e}");
        }
    }
}

unsafe fn identity(e: &IUIAutomationElement, pid: i32) -> ComResult<String> {
    let raw = e.GetRuntimeId()?;
    if raw.is_null() {
        return Err(windows::core::Error::empty());
    }
    let id = RuntimeId(raw);
    if SafeArrayGetDim(id.0) != 1 || SafeArrayGetElemsize(id.0) != 4 {
        return Err(windows::core::Error::empty());
    }
    let lo = SafeArrayGetLBound(id.0, 1)?;
    let hi = SafeArrayGetUBound(id.0, 1)?;
    if !(0..128).contains(&(i64::from(hi) - i64::from(lo))) {
        return Err(windows::core::Error::empty());
    }
    let mut parts = Vec::new();
    for index in lo..=hi {
        let mut v = 0i32;
        SafeArrayGetElement(id.0, &index, (&mut v as *mut i32).cast())?;
        parts.push(v.to_string());
    }
    Ok(format!("{pid}:{}", parts.join(",")))
}

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() }
    }
}

pub(super) struct Provider {
    ui: IUIAutomation,
    walker: IUIAutomationTreeWalker,
    cache: IUIAutomationCacheRequest,
    selector: IUIAutomationCacheRequest,
    _apartment: Apartment,
}

impl Provider {
    pub(super) fn new() -> Result<Self, String> {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED)
                .ok()
                .map_err(|e| e.to_string())?;
            let apartment = Apartment;
            let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let ui: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| e.to_string())?;
            let walker = ui.ControlViewWalker().map_err(|e| e.to_string())?;
            let cache = ui.CreateCacheRequest().map_err(|e| e.to_string())?;
            for property in [
                UIA_NamePropertyId,
                UIA_ProcessIdPropertyId,
                UIA_ControlTypePropertyId,
                UIA_AutomationIdPropertyId,
                UIA_BoundingRectanglePropertyId,
                UIA_IsEnabledPropertyId,
                UIA_IsPasswordPropertyId,
                UIA_IsOffscreenPropertyId,
                UIA_HasKeyboardFocusPropertyId,
            ] {
                cache.AddProperty(property).map_err(|e| e.to_string())?;
            }
            let selector = ui.CreateCacheRequest().map_err(|e| e.to_string())?;
            for property in [
                UIA_NamePropertyId,
                UIA_AutomationIdPropertyId,
                UIA_ControlTypePropertyId,
                UIA_IsPasswordPropertyId,
            ] {
                selector.AddProperty(property).map_err(|e| e.to_string())?;
            }
            for &(pattern, _) in PATTERNS {
                cache.AddPattern(pattern).map_err(|e| e.to_string())?;
            }
            Ok(Self {
                ui,
                walker,
                cache,
                selector,
                _apartment: apartment,
            })
        }
    }

    pub(super) fn call(&self, request: &Value) -> Result<Value, String> {
        desktop::check()?;
        match request["operation"].as_str() {
            Some("foreground" | "windows" | "focus_window") => desktop::call(request),
            Some("capabilities") => Ok(
                json!({"available":true,"provider":NAME,"scopes":["foreground_window","taskbar"],"scope":"foreground_window","window_operations":true,"semantic_steps":true}),
            ),
            Some("run_ui_steps") => self.steps(&request["element"]),
            _ => self.scan(
                request,
                desktop::foreground()?,
                Instant::now() + Duration::from_secs(4),
                None,
            ),
        }
    }

    unsafe fn describe(e: &IUIAutomationElement) -> ComResult<Value> {
        let id = identity(e, e.CachedProcessId()?)?;
        let password = e.CachedIsPassword()?.as_bool() || e.CurrentIsPassword()?.as_bool();
        let name = if password {
            String::new()
        } else {
            e.CachedName()?.to_string().chars().take(4096).collect()
        };
        let rect = e.CachedBoundingRectangle()?;
        let patterns: Vec<_> = PATTERNS
            .iter()
            .filter_map(|&(id, label)| e.GetCachedPattern(id).ok().map(|_| label))
            .collect();
        let value = if !password && patterns.contains(&"Value") {
            e.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                .and_then(|p| p.CurrentValue())
                .ok()
                .map(|s| s.to_string().chars().take(1024).collect::<String>())
        } else {
            None
        };
        let toggle = if patterns.contains(&"Toggle") {
            e.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId)
                .and_then(|p| p.CurrentToggleState())
                .ok()
                .map(|s| match s.0 {
                    0 => "Off",
                    1 => "On",
                    _ => "Indeterminate",
                })
        } else {
            None
        };
        Ok(
            json!({"element_id":id,"name":name,"control_type":control_type(e.CachedControlType()?),
            "automation_id":e.CachedAutomationId()?.to_string(),"password":password,"source":"uia",
            "enabled":e.CachedIsEnabled()?.as_bool(),"offscreen":e.CachedIsOffscreen()?.as_bool(),
            "focused":e.CachedHasKeyboardFocus()?.as_bool(),"patterns":patterns,"value":value,"toggle_state":toggle,
            "bounds":{"x":rect.left,"y":rect.top,"width":i64::from(rect.right)-i64::from(rect.left),"height":i64::from(rect.bottom)-i64::from(rect.top)}}),
        )
    }

    // Query expensive live values and patterns only for possible matches. The
    // walker still visits every node so duplicate matches remain detectable.
    unsafe fn candidate(
        &self,
        e: &IUIAutomationElement,
        query: &serde_json::Map<String, Value>,
    ) -> ComResult<Value> {
        let name = if e.CachedIsPassword()?.as_bool() {
            String::new()
        } else {
            e.CachedName()?.to_string().chars().take(4096).collect()
        };
        let fields = json!({"name": name, "automation_id": e.CachedAutomationId()?.to_string(),
            "control_type":control_type(e.CachedControlType()?)});
        if automation::find(&[fields], query).is_empty() {
            return Ok(Value::Null);
        }
        Self::describe(&e.BuildUpdatedCache(&self.cache)?)
    }

    fn scan(
        &self,
        request: &Value,
        hwnd: HWND,
        deadline: Instant,
        mut controls: Option<&mut Vec<(String, IUIAutomationElement)>>,
    ) -> Result<Value, String> {
        let taskbar =
            request["operation"] == "taskbar_tree" || request["element"]["scope"] == "taskbar";
        let scope = if taskbar {
            "taskbar"
        } else {
            "foreground_window"
        };
        let selector = if controls.is_some() {
            Some(
                request["selector"]
                    .as_object()
                    .ok_or("Missing semantic selector")?,
            )
        } else {
            None
        };
        let cache = if selector.is_some() {
            &self.selector
        } else {
            &self.cache
        };
        let mut queue = VecDeque::new();
        let roots = if taskbar {
            desktop::enumerate(true)?
        } else {
            vec![hwnd]
        };
        for root in roots {
            let e = unsafe { self.ui.ElementFromHandleBuildCache(root, cache) }
                .map_err(|e| e.to_string())?;
            queue.push_back((e, Value::Null, 0u32));
        }
        let mut elements = Vec::new();
        let mut unavailable = 0;
        let mut visited = 0;
        let mut truncated = false;
        let mut title = Value::Null;
        let action = !matches!(request["operation"].as_str(), Some("tree" | "taskbar_tree"));
        while let Some((e, parent, depth)) = queue.pop_front() {
            if Instant::now() >= deadline || visited >= MAX_NODES {
                truncated = true;
                break;
            }
            visited += 1;
            let mut item = match unsafe {
                match selector {
                    Some(query) => self.candidate(&e, query),
                    None => Self::describe(&e),
                }
            } {
                Ok(item) => item,
                Err(_) => {
                    unavailable += 1;
                    continue;
                }
            };
            if depth == 0 {
                title = item["name"].clone();
            }
            if action && item["element_id"] == request["element"]["element_id"] {
                if Instant::now() >= deadline {
                    return Err("Deadline expired before UIA action".into());
                }
                return unsafe { Self::perform(request, hwnd, &e, &item, deadline) };
            }
            let mut child = unsafe { self.walker.GetFirstChildElementBuildCache(&e, cache) };
            loop {
                let next = match child {
                    Ok(next) => next,
                    // A successful COM call with a null interface ends enumeration.
                    Err(e) if e.code() == windows::core::Error::empty().code() => break,
                    Err(_) => {
                        unavailable += 1;
                        break;
                    }
                };
                if depth >= 12 || visited + queue.len() >= MAX_NODES || Instant::now() >= deadline {
                    truncated = true;
                    break;
                }
                child = unsafe { self.walker.GetNextSiblingElementBuildCache(&next, cache) };
                queue.push_back((next, item["element_id"].clone(), depth + 1));
            }
            if item["offscreen"] == false
                && item["bounds"]["width"].as_i64() > Some(0)
                && item["bounds"]["height"].as_i64() > Some(0)
            {
                item["depth"] = json!(depth);
                item["scope"] = json!(scope);
                item["parent_id"] = parent;
                if let Some(live) = controls.as_deref_mut() {
                    live.push((
                        item["element_id"]
                            .as_str()
                            .ok_or("Missing runtime ID")?
                            .to_owned(),
                        e,
                    ));
                }
                elements.push(item);
            }
        }
        if action {
            return Err(
                "STALE_TARGET: UIA control disappeared or was outside traversal limits".into(),
            );
        }
        if elements.is_empty() && unavailable > 0 {
            return Err("UIA_TREE_UNAVAILABLE: controls changed during traversal".into());
        }
        desktop::check()?;
        if desktop::foreground()? != hwnd {
            return Err("STALE_TARGET: foreground window changed".into());
        }
        if taskbar {
            title = desktop::info(hwnd)["title"].take();
        }
        Ok(
            json!({"available":true,"provider":NAME,"scope":scope,"truncated":truncated,
            "unavailable_nodes":unavailable,"elements":elements,"active_window":{"title":title,"handle":hwnd.0 as usize}}),
        )
    }

    unsafe fn perform(
        request: &Value,
        hwnd: HWND,
        e: &IUIAutomationElement,
        item: &Value,
        deadline: Instant,
    ) -> Result<Value, String> {
        let expected = &request["element"];
        if ["name", "automation_id", "control_type"]
            .iter()
            .any(|k| item[*k] != expected[*k])
            || identity(e, e.CurrentProcessId().map_err(|e| e.to_string())?)
                .map_err(|e| e.to_string())?
                != expected["element_id"]
        {
            return Err("STALE_TARGET: UIA identity changed".into());
        }
        if item["password"] != false || e.CurrentIsPassword().map_err(|e| e.to_string())?.as_bool()
        {
            return Err("UIA target is a password control".into());
        }
        if !e.CurrentIsEnabled().map_err(|e| e.to_string())?.as_bool()
            || e.CurrentIsOffscreen().map_err(|e| e.to_string())?.as_bool()
        {
            return Err("UIA target disabled or offscreen".into());
        }
        let check = || {
            desktop::check()?;
            if Instant::now() >= deadline {
                return Err("Deadline expired before UIA action".to_string());
            }
            if desktop::foreground()? != hwnd {
                return Err("STALE_TARGET: foreground window changed".to_string());
            }
            Ok(())
        };
        let operation = request["operation"]
            .as_str()
            .ok_or("Missing UIA operation")?;
        let result = match operation {
            "invoke" => {
                let p = e
                    .GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                    .map_err(|e| e.to_string())?;
                check()?;
                p.Invoke()
            }
            "toggle" => {
                let p = e
                    .GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId)
                    .map_err(|e| e.to_string())?;
                check()?;
                p.Toggle()
            }
            "set_value" => {
                let p = e
                    .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                    .map_err(|e| e.to_string())?;
                if p.CurrentIsReadOnly().map_err(|e| e.to_string())?.as_bool() {
                    return Err("UIA value is read-only".into());
                }
                let value = BSTR::from(request["value"].as_str().ok_or("Missing value")?);
                check()?;
                p.SetValue(&value)
            }
            _ => return Err("Unknown UIA operation".into()),
        };
        result.map_err(|e| format!("UIA action failed; outcome uncertain: {e}"))?;
        Ok(json!({"operation":operation,"acknowledged":true}))
    }
}

impl Provider {
    fn steps(&self, batch: &Value) -> Result<Value, String> {
        let hwnd = desktop::foreground()?;
        let pinned = desktop::info(hwnd);
        automation::validate_window(&pinned)?;
        if batch
            .get("window")
            .is_some_and(|w| !automation::same_window(w, &pinned))
        {
            return Err("Expected foreground window changed".into());
        }
        // Keep COM references only between a single step's unique selection and
        // its mutation. Every new step (including a wait poll) takes a new tree.
        let mut controls = Vec::new();
        automation::steps::run(batch, |request, deadline| {
            desktop::check()?;
            if desktop::foreground()? != hwnd
                || !automation::same_window(&pinned, &desktop::info(hwnd))
            {
                return Err("Foreground window changed during batch".into());
            }
            let deadline = deadline.min(Instant::now() + Duration::from_secs(4));
            if request["operation"] == "tree" {
                controls.clear();
                return self.scan(request, hwnd, deadline, Some(&mut controls));
            }
            let target = request["element"]["element_id"]
                .as_str()
                .ok_or("Missing UIA target")?;
            let mut matches = controls.drain(..).filter(|(id, _)| id == target);
            let (_, element) = matches.next().ok_or("UIA target disappeared")?;
            if matches.next().is_some() {
                return Err("Duplicate UIA runtime ID".into());
            }
            unsafe {
                let current = element
                    .BuildUpdatedCache(&self.cache)
                    .map_err(|e| e.to_string())?;
                let item = Self::describe(&current).map_err(|e| e.to_string())?;
                Self::perform(request, hwnd, &current, &item, deadline)
            }
        })
    }
}
