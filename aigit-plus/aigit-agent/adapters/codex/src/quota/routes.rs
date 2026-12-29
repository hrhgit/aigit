//! Resolve provider/model and group membership from the same local model
//! catalog as launch. The quota report itself is not a membership list.
use serde_json::Value;

pub(super) struct Scope<'a> {
    pub catalog: &'a [&'a str],
    pub providers: &'a Value,
    pub settings: &'a Value,
    pub logins: Option<&'a [Value]>,
    pub pin: Option<&'a str>,
}

#[derive(PartialEq)]
pub(super) enum Choice {
    Login { pin: String, credits: bool },
    Key(String),
    Unresolved,
}

fn contains(list: &Value, key: &str) -> bool {
    list.as_array()
        .is_some_and(|items| items.iter().any(|v| v == key))
}

impl Scope<'_> {
    pub fn choices(&self, model: &str) -> Vec<Choice> {
        let mut out = Vec::new();
        if !self.catalog.contains(&model) {
            return out;
        }
        let Some((prefix, name)) = model.split_once('/') else {
            return out;
        };
        if !matches!(prefix, "auto" | "group") {
            self.member(model, &Value::Null, &mut out);
            return out;
        }
        let slug = name
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|p| !p.is_empty())
            .collect::<Vec<_>>()
            .join("-")
            .to_lowercase();
        let id = if prefix == "auto" {
            format!("auto-{slug}")
        } else {
            name.to_owned()
        };
        let group = self.providers["groups"]
            .as_array()
            .and_then(|gs| gs.iter().find(|g| g["id"] == id))
            .unwrap_or(&Value::Null);
        if group["disabled"] == true
            || ["rules", "match", "caps", "classifier", "ruleOnly"]
                .iter()
                .any(|k| !group[*k].is_null())
        {
            return out;
        }
        if let Some(members) = group["members"].as_array() {
            for m in members {
                if let Some(member) = m.as_str() {
                    self.member(member, group, &mut out);
                } else {
                    out.push(Choice::Unresolved);
                }
            }
        }
        // Saved auto groups keep deliberate removals in 'seen'. Only newly
        // discovered models join those members on the next catalog refresh.
        if prefix == "auto"
            && (group.is_null() || group["seen"].as_array().is_some_and(|s| !s.is_empty()))
        {
            if self.providers["noAutoGroups"] == true || self.settings.get("modelSameAs").is_some()
            {
                return vec![Choice::Unresolved];
            }
            for member in self.catalog {
                let Some((provider, model)) = member.split_once('/') else {
                    continue;
                };
                if model == name
                    && !matches!(provider, "auto" | "group")
                    && !contains(&self.providers["autoGroupSkip"], provider)
                    && !contains(&group["seen"], member)
                {
                    self.member(member, group, &mut out);
                }
            }
        }
        out
    }

    fn member(&self, member: &str, group: &Value, out: &mut Vec<Choice>) {
        if contains(&group["off"], member) {
            return;
        }
        let (path, fixed) = member
            .split_once('#')
            .map_or((member, None), |(path, id)| (path, Some(id)));
        let path = path.split_once(':').map_or(path, |(path, _)| path);
        let Some((provider, model)) = path.split_once('/') else {
            out.push(Choice::Unresolved);
            return;
        };
        let Some(p) = self.providers["providers"]
            .as_array()
            .and_then(|ps| ps.iter().find(|p| p["id"] == provider))
        else {
            out.push(Choice::Unresolved);
            return;
        };
        if p["disabled"] == true
            || p["off"] == true
            || contains(&p["off"], model)
            || contains(&p["off"], path)
        {
            return;
        }
        if p["onlyAgents"]
            .as_array()
            .is_some_and(|a| !a.is_empty() && !contains(&p["onlyAgents"], "codex"))
        {
            return;
        }
        if !self.catalog.contains(&path) || !p["fallback"].is_null() {
            out.push(Choice::Unresolved);
            return;
        }
        if provider != "codex"
            || p["key"].as_str().is_some_and(|k| !k.is_empty())
            || p["keys"].as_array().is_some_and(|ks| !ks.is_empty())
        {
            out.push(Choice::Key(provider.into()));
            return;
        }
        let Some(logins) = self.logins else {
            out.push(Choice::Unresolved);
            return;
        };
        let assigned = p["agentAccounts"]["codex"].as_str();
        if !logins.iter().any(|l| l["agent"] == provider) {
            out.push(Choice::Unresolved);
            return;
        }
        for login in logins.iter().filter(|l| l["agent"] == provider) {
            if login["on"] != true
                || login["paused"] == true
                || login["lapsed"].as_str().is_some_and(|v| !v.is_empty())
            {
                continue;
            }
            let Some((id, user)) = login["id"].as_str().zip(login["user"].as_str()) else {
                out.push(Choice::Unresolved);
                continue;
            };
            let pin = format!("{provider}/{id}");
            if fixed.is_some_and(|f| f != id)
                || assigned.is_some_and(|f| f != id && f != user)
                || self.pin.is_some_and(|f| f != pin)
                || group["accounts"]
                    .as_array()
                    .is_some_and(|a| !a.is_empty() && !a.iter().any(|v| v == &pin))
            {
                continue;
            }
            if let Some(list) = p["accountModels"].get(user)
                && !contains(list, model)
            {
                if p["accountModelsSeen"]
                    .get(user)
                    .is_some_and(|seen| !contains(seen, model))
                {
                    out.push(Choice::Unresolved);
                }
                continue;
            }
            let choice = Choice::Login {
                pin,
                credits: !contains(&self.settings["codexNoCredits"], user),
            };
            if !out.contains(&choice) {
                out.push(choice);
            }
        }
    }
}
