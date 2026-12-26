//! The menu on the agent's side (the Mac's menu bar, the tray on Windows), as the core sees it: the providers and their
//! settings (providers) put into it, what the user picks and types there read from its inbox and kept as kalino login
//! keeps it, the ChatGPT sign-in done through it, and the run handed a new planner when another model is picked, there
//! or by kalino login in another terminal. A secret never goes back to the menu: it shows only whether one is set.

use crate::choose::plan_models;
use crate::providers::{all_settings, capped, catalog, defined, gaps, keep, layered, listed, name, read_secret, saved,
                       signed_in, use_of, value, wrong, Cfg, Provider, SettingsError, GROUPS, PAID};
use kalino_base::exceptions::Exception;
use kalino_base::lang::tr;
use kalino_base::lexicon::sign_in_failed_line;
use kalino_base::places;
use kalino_desktop::drive::Desktop;
use kalino_models::chatgpt::{self, SignIn};
use kalino_planner::hosted::InferencePreferences;
use kalino_models::spend::{cap_of, priced, Ledger};
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

pub fn preferences(cfg: &Cfg) -> InferencePreferences {
    let reasoning = match cfg.get("reasoning").and_then(Value::as_str) {
        Some(r @ ("off" | "low" | "medium" | "xhigh")) => r,
        _ => "low",
    };
    InferencePreferences { reasoning: reasoning.into(), fast: value(cfg, "speed") == "priority" }
}

/// Providers whose models the menu lists to pick from.
pub const LISTS: [&str; 2] = ["chatgpt", "openai"];
/// Seconds between two looks at the settings file, for what another terminal puts in use.
pub const FOLLOWS: f64 = 1.0;
/// Seconds before the inbox is read again when the agent did not answer (it restarts, say).
pub const INBOX_AGAIN: f64 = 1.0;

/// What makes a planner on a provider with its settings; why it could not.
pub type Make<P> = Box<dyn Fn(&str, &Cfg) -> Result<P, String> + Send>;
/// What hands the run a planner, with the model's name.
pub type Hand<P> = Box<dyn FnMut(P, &str) + Send>;
/// What asks a provider for its models: them, and whether the first is to be the one it uses (see Providers); None
/// when they could not be listed (the menu keeps the ones it had).
pub type List = Box<dyn Fn(&str, &Cfg) -> Option<(Vec<String>, bool)> + Send>;
/// Where a line said goes.
pub type Say = Box<dyn Fn(&str) + Send>;

/// A browser sign-in under way: the page to open, the port on the agent's machine its answer comes back to, and the
/// grant (kept) from that answer; why not.
pub trait Pending: Send {
    fn url(&self) -> String;
    fn port(&self) -> u16;
    fn finish(&self, query: &Cfg) -> Result<Cfg, String>;
}

impl Pending for SignIn {
    fn url(&self) -> String {
        self.url.clone()
    }

    fn port(&self) -> u16 {
        self.port
    }

    fn finish(&self, query: &Cfg) -> Result<Cfg, String> {
        SignIn::finish(self, query).map_err(|e| e.to_string())
    }
}

/// What begins a browser sign-in for the plan kept at a path.
pub type Begin = Box<dyn Fn(&Path) -> Result<Box<dyn Pending>, String> + Send>;
/// What lists the models of the plan signed in at a path.
pub type PlanModels = Box<dyn Fn(&Path) -> Result<Vec<String>, String> + Send>;

/// The ChatGPT plan's side of the menu: a browser sign-in begun for the plan kept at a path, and the models the plan
/// signed in there lists. OpenAI's (the default); a test stands in for them, as Python's test does.
pub struct Plan {
    pub begin: Begin,
    pub models: PlanModels,
}

impl Default for Plan {
    fn default() -> Plan {
        Plan {
            begin: Box::new(|store| {
                SignIn::new(store, &chatgpt::host_file(), chatgpt::PORT)
                    .map(|s| Box::new(s) as Box<dyn Pending>).map_err(|e| e.to_string())
            }),
            models: Box::new(|store| plan_models(store).map_err(|e| e.to_string())),
        }
    }
}

/// The settings, what the menu shows, and the switch. `make(kind, settings)` makes a planner, `hand(planner, name)`
/// hands it to the run; `list(kind, settings)` asks a provider for its models, and says whether the first is to be the
/// one it uses when the one it is set to is none of them (the user's own server: the model is the server's to say).
/// The run's own provider (from its command line) is `first`: its settings count for this run, over the kept ones,
/// and are not kept. On a desktop (on), what is said goes to its chat and the menu as it stands to its menu; with
/// `following` the run also goes over to what another terminal puts in use: kalino login's model there, or after kalino
/// logout the planner given, which has none.
pub struct Providers<P> {
    pub store: PathBuf,
    pub plan_store: PathBuf,
    pub settings: Cfg,
    pub given: Map<String, Value>,
    pub choices: Map<String, Value>,
    pub email: String,
    pub note: String,
    pub tone: String,
    /// the provider in use, as the settings file had it last
    pub known: (String, Cfg),
    tune: Option<Box<dyn Fn(InferencePreferences) + Send>>,
    disconnect: Option<Box<dyn Fn() + Send>>,
    input: Option<Box<dyn Fn(&Value) + Send>>,
    active_model: String,
    signin: Option<Box<dyn Pending>>,
    plan: Plan,
    desk: Option<Arc<dyn Desktop>>,
    none: Option<(P, String)>,
    make: Make<P>,
    hand: Hand<P>,
    list: List,
    say: Say,
}

/// The models a provider serves for the menu (List): of a built-in paid API, those Kalino has prices for (the ones
/// whose spending can be capped); of an API the user defined, all of them; of the user's own server, all of them, the
/// best first, its best to be the one it uses unless picked.
pub fn served(store: &Path, say: Say) -> List {
    let store = store.to_path_buf();
    Box::new(move |kind: &str, cfg: &Cfg| {
        use kalino_models::server::{local_models, ranked};
        if kind == "server" {
            let found: Vec<String> = local_models(&[value(cfg, "url").as_str()], 5.0, &value(cfg, "key")).into_iter()
                .map(|(_, m, _)| m).collect();
            return Some((ranked(&found), true));
        }
        let got = listed(kind, cfg, &store).unwrap_or_else(|e| crate::providers::Listed { why: e.0, ..Default::default() });
        if !got.why.is_empty() {
            let title = crate::providers::provider(kind, &store).ok().flatten().map(|b| b.title).unwrap_or_default();
            say(&format!("{title}'s models were not listed: {}", got.why));
            return None;
        }
        let models = if PAID.contains(&kind) { got.models.into_iter().filter(|m| priced(m)).collect() } else { got.models };
        Some((models, false))
    })
}

fn object(v: Option<&Value>) -> Cfg {
    v.and_then(Value::as_object).cloned().unwrap_or_default()
}

impl<P> Providers<P> {
    pub fn new(make: Make<P>, hand: Hand<P>, list: List, first: (&str, &Cfg), store: &Path, plan_store: &Path, say: Say)
        -> Result<Providers<P>, SettingsError> {
        let mut settings = all_settings(store)?;
        let (kind, cfg) = first;
        let mut given = Map::new();
        if !kind.is_empty() {
            let own: Cfg = cfg.iter().filter(|(_, v)| !v.is_null() && v.as_str() != Some(""))
                .map(|(k, v)| (k.clone(), json!(kalino_base::py::str_of(v)))).collect();
            given.insert(kind.into(), Value::Object(own));
        }
        settings.insert("use".into(), json!(kind));
        let mut menu = Providers { store: store.into(), plan_store: plan_store.into(), settings, given, choices: Map::new(),
                                   email: String::new(), note: String::new(), tone: String::new(),
                                   known: (String::new(), Cfg::new()), signin: None, plan: Plan::default(), desk: None,
                                   none: None, make, hand, tune: None, disconnect: None, input: None, active_model: value(cfg, "model"),
                                   list, say };
        menu.known = menu.kept();
        Ok(menu)
    }

    /// Only explicit command-line settings override the saved preferences until the tray changes them.
    pub fn inference(mut self, overrides: Cfg, tune: impl Fn(InferencePreferences) + Send + 'static,
                     disconnect: impl Fn() + Send + 'static) -> Self {
        let mut own = object(self.given.get("chatgpt"));
        own.shift_remove("speed");
        own.shift_remove("reasoning");
        own.extend(overrides);
        self.given.insert("chatgpt".into(), Value::Object(own));
        self.tune = Some(Box::new(tune));
        self.disconnect = Some(Box::new(disconnect));
        self
    }

    pub fn input(mut self, f: impl Fn(&Value) + Send + 'static) -> Self {
        self.input = Some(Box::new(f));
        self
    }

    pub fn on(mut self, desk: Arc<dyn Desktop>) -> Providers<P> {
        self.desk = Some(desk);
        self
    }

    /// With the ChatGPT plan's side stood in for.
    pub fn with_plan(mut self, plan: Plan) -> Providers<P> {
        self.plan = plan;
        self
    }

    /// Going over to what another terminal puts in use; `none` (the planner while there is no model, its words on how
    /// to pick one `how`) after kalino logout there.
    pub fn following(mut self, none: P, how: &str) -> Providers<P> {
        self.none = Some((none, how.to_string()));
        self
    }

    fn catalog(&self) -> Result<Vec<(String, Provider)>, SettingsError> {
        catalog(&self.store)
    }

    fn using(&self) -> String {
        value(&self.settings, "use")
    }

    /// A provider's settings for this run: this run's own, over the kept ones (layered).
    pub fn config(&self, kind: &str) -> Result<Cfg, SettingsError> {
        let mut out = layered(kind, &object(self.settings.get(kind)), &self.store)?;
        out.extend(object(self.given.get(kind)));
        Ok(out)
    }

    pub fn value(&self, kind: &str, field: &str) -> Result<String, SettingsError> {
        Ok(value(&self.config(kind)?, field))
    }

    pub fn missing(&self, kind: &str) -> Result<Vec<String>, SettingsError> {
        gaps(kind, &self.config(kind)?, &self.plan_store, &self.store)
    }

    fn choices_of(&self, kind: &str) -> Vec<String> {
        self.choices.get(kind).and_then(Value::as_array).map(|l| l.iter().filter_map(Value::as_str).map(str::to_string).collect())
            .unwrap_or_default()
    }

    /// The menu as it should look: the model in use, the last word on what happened, and every provider by group with
    /// its fields (a secret as whether it is set).
    pub fn status(&self) -> Result<Value, SettingsError> {
        let (using, cat) = (self.using(), self.catalog()?);
        let mut groups = Vec::new();
        for g in GROUPS {
            let mut listed = Vec::new();
            for (kind, b) in cat.iter().filter(|(_, b)| b.group == g) {
                let missing = self.missing(kind)?;
                let mut fields = Vec::new();
                for f in &b.fields {
                    let mut d = Map::from_iter([("name".to_string(), json!(f.name)), ("title".to_string(), json!(tr(f.title, &[]))),
                                                ("missing".to_string(), json!(missing.iter().any(|m| m == f.name)))]);
                    if f.secret {
                        d.insert("secret".into(), json!(true));
                        d.insert("set".into(), json!(!self.value(kind, f.name)?.is_empty()));
                    } else {
                        d.insert("value".into(), json!(self.value(kind, f.name)?));
                        let choices = self.choices_of(kind);
                        if f.name == "model" && !choices.is_empty() {
                            d.insert("choices".into(), json!(choices));
                        }
                    }
                    fields.push(Value::Object(d));
                }
                let detail = if kind == "chatgpt" && !self.email.is_empty() {
                    tr("Signed in as {email}", &[("email", &self.email)])
                } else if missing.iter().any(|m| m == "login") {
                    tr("Not signed in", &[])
                } else if !missing.is_empty() {
                    self.needs(kind, &missing)?
                } else if capped(kind, &self.store)? {
                    self.spent(kind)?
                } else {
                    String::new()
                };
                let mut one = Map::from_iter([("id".to_string(), json!(kind)), ("title".to_string(), json!(tr(&b.title, &[]))),
                                              ("detail".to_string(), json!(detail)), ("ready".to_string(), json!(missing.is_empty())),
                                              ("needs".to_string(), json!(missing))]);
                if !b.login.is_empty() {
                    one.insert("login".into(), json!(tr(b.login, &[])));
                }
                one.insert("fields".into(), Value::Array(fields));
                listed.push(Value::Object(one));
            }
            groups.push(json!({"title": tr(g, &[]), "providers": listed}));
        }
        let said = if cat.iter().any(|(k, _)| *k == using) { name(&using, &self.config(&using)?, &self.store)? }
                   else { tr("none yet, pick one below", &[]) };
        let account = json!({"signed_in": signed_in(&self.plan_store), "email": self.email,
                             "waiting": self.signin.is_some()});
        let p = preferences(&self.config("chatgpt")?);
        Ok(json!({"use": using, "name": said, "note": self.note, "tone": self.tone, "account": account,
                  "reasoning": p.reasoning, "speed": if p.fast { "priority" } else { "" },
                  "models": self.models(&using)?, "groups": groups}))
    }

    /// What the menu offers to pick a model from: the models of the provider in use (its list, or the one it is set
    /// to), then those of each provider with a list, then the one each other provider with all it needs is set to, the
    /// one in use ticked.
    fn models(&self, using: &str) -> Result<Vec<Value>, SettingsError> {
        let cat = self.catalog()?;
        let mut order: Vec<String> = Vec::new();
        for kind in std::iter::once(using.to_string()).chain(LISTS.iter().map(|s| s.to_string())).chain(cat.iter().map(|(k, _)| k.clone())) {
            if !order.contains(&kind) {
                order.push(kind);
            }
        }
        let mut out = Vec::new();
        for kind in order {
            let Some((_, b)) = cat.iter().find(|(k, _)| *k == kind) else { continue };
            if kind == "chatgpt" && !signed_in(&self.plan_store) { continue; }
            let now = self.value(&kind, "model")?;
            let mut names = self.choices_of(&kind);
            if names.is_empty() && !now.is_empty() && (kind == using || self.missing(&kind)?.is_empty()) {
                names = vec![now.clone()];
            }
            for m in names {
                out.push(json!({"provider": kind, "title": tr(&b.title, &[]), "model": m, "on": kind == using && m == now}));
            }
        }
        Ok(out)
    }

    /// What a paid provider has spent so far against its cap, for the menu; empty before its first call.
    fn spent(&self, kind: &str) -> Result<String, SettingsError> {
        let path = places::data().join("spend").join(format!("{kind}.json"));
        if !path.exists() {
            return Ok(String::new());
        }
        let prices = crate::providers::provider(kind, &self.store)?.and_then(|b| b.prices);
        let spent = Ledger::new(path, 0.0, prices).spent().unwrap_or(0.0);
        let cap = cap_of(&self.value(kind, "cap")?).unwrap_or(0.0);
        Ok(tr("spent ${spent} of ${cap}", &[("spent", &format!("{spent:.2}")), ("cap", &format!("{cap:.2}"))]))
    }

    /// What a provider still needs, named for the menu.
    fn needs(&self, kind: &str, missing: &[String]) -> Result<String, SettingsError> {
        let cat = self.catalog()?;
        let b = &cat.iter().find(|(k, _)| k == kind).expect("a provider of the catalog").1;
        let titles: Vec<String> = missing.iter().filter(|m| *m != "login")
            .filter_map(|m| b.fields.iter().find(|f| f.name == m)).map(|f| tr(f.title, &[])).collect();
        Ok(tr("still to fill in: {fields}", &[("fields", &titles.join(&tr(", ", &[])))]))
    }

    /// The last word on what happened, in its tone ("ok", "wait", "error" or none): said in the run's lines and in the
    /// desktop's chat too; then the menu, as it stands now, to the desktop's.
    fn post(&mut self, note: &str, tone: &str) {
        self.note = note.to_string();
        self.tone = if note.is_empty() { String::new() } else { tone.to_string() };
        if !note.is_empty() {
            (self.say)(note);
            if let Some(desk) = self.desk.as_ref().filter(|d| d.serves("chat")) {
                desk.chat("note", note, "", "", tone);
            }
        }
        self.show();
    }

    /// The menu as it stands now, to the desktop's; one update missed is no harm: the next one carries all of it.
    pub fn show(&self) {
        let Some(desk) = self.desk.as_ref().filter(|d| d.serves("providers")) else { return };
        let shown = self.status().map_err(|e| e.0).and_then(|status| desk.providers(&status).map_err(|e| e.to_string()));
        if let Err(why) = shown {
            (self.say)(&format!("the menu missed an update: {why}"));
        }
    }

    /// What the user did in the menu: a setting set ("set"), a provider used ("use"), the ChatGPT sign-in begun
    /// ("login") and its answer come back ("signin").
    pub fn handle(&mut self, e: &Value) -> Result<(), SettingsError> {
        let kind = e.get("provider").and_then(Value::as_str).unwrap_or("").to_string();
        let what = e.get("kind").and_then(Value::as_str).unwrap_or("");
        if matches!(what, "typed" | "resume" | "answer") {
            if let Some(f) = &self.input { f(e); }
            return Ok(());
        }
        if matches!(what, "logout_chatgpt" | "switch_chatgpt") {
            crate::providers::log_out_chatgpt(&self.plan_store)?;
            if let Some(disconnect) = &self.disconnect { disconnect(); }
            self.signin = None;
            self.email.clear();
            self.choices.shift_remove("chatgpt");
            if let Some(Value::Object(own)) = self.given.get_mut("chatgpt") { own.shift_remove("model"); }
            let mut using = self.using();
            if using == "chatgpt" {
                using.clear();
                self.active_model.clear();
                let none = (self.make)("", &Cfg::new()).map_err(SettingsError)?;
                (self.hand)(none, "");
            }
            self.settings = crate::providers::forget_plan_model(&self.store)?;
            self.settings.insert("use".into(), json!(using));
            if what == "switch_chatgpt" { self.login(); }
            else { self.post(&tr("Signed out of ChatGPT", &[]), "ok"); }
            return Ok(());
        }
        if what == "signin" {
            return self.signed(&object(e.get("query")));
        }
        if !self.catalog()?.iter().any(|(k, _)| *k == kind) {
            return Ok(());
        }
        if what == "login" {
            self.login();
        } else if matches!(what, "set" | "use") {
            let refused = self.set(&kind, &object(e.get("set")))?;
            if !refused.is_empty() {
                self.post(&refused, "error");
            } else if what == "use" || kind == self.using() || e.get("use").is_some_and(kalino_base::py::truthy) {
                self.use_provider(&kind, "")?;
            } else {
                self.post("", "");
            }
        }
        Ok(())
    }

    /// An event from the menu's inbox as its reader takes it: what goes wrong in it is said in the menu too (Python
    /// names the error's kind: a settings file that cannot be read is a SettingsError).
    pub fn take(&mut self, e: &Value) {
        if let Err(why) = self.handle(e) {
            (self.say)(&why.0);
            self.post(&tr("Something went wrong: {error}", &[("error", &format!("{}: {}", Exception::SettingsError, why.0))]),
                      "error");
        }
        self.known = self.kept();                // its own doing: nothing to go over to
    }

    /// Keep what the user typed; what was refused, in words (empty when nothing was).
    fn set(&mut self, kind: &str, values: &Cfg) -> Result<String, SettingsError> {
        let cat = self.catalog()?;
        let b = &cat.iter().find(|(k, _)| k == kind).expect("a provider of the catalog").1;
        let given: Cfg = values.iter().filter(|(k, v)| b.fields.iter().any(|f| f.name == k.as_str())
            || kind == "chatgpt" && matches!((k.as_str(), v.as_str()),
                ("reasoning", Some("off" | "low" | "medium" | "xhigh")) | ("speed", Some("" | "priority"))))
            .map(|(k, v)| (k.clone(), json!(kalino_base::py::str_of(v).trim()))).collect();
        if let Some(refused) = given.iter().map(|(k, v)| wrong(kind, k, v.as_str().unwrap_or(""))).find(|w| !w.is_empty()) {
            return Ok(refused);
        }
        if given.is_empty() {
            return Ok(String::new());
        }
        let using = self.using();
        self.settings = keep(kind, &given, false, &self.store, &|line| (self.say)(line))?;
        if let Some(Value::Object(own)) = self.given.get_mut(kind) {
            for k in given.keys() {               // what the user types now counts over what the run was started with
                own.remove(k);
            }
        }
        self.settings.insert("use".into(), json!(using));
        let lists = LISTS.contains(&kind) || defined(&self.store)?.0.iter().any(|(k, _)| k == kind);
        if (lists && given.contains_key("key")) || (kind == "server" && (given.contains_key("url") || given.contains_key("key"))) {
            self.list_models(kind)?;             // the models it serves, now that it can be asked
        }
        Ok(String::new())
    }

    /// The models a provider serves, for the menu; of the user's own server, its best kept as its model unless picked.
    fn list_models(&mut self, kind: &str) -> Result<(), SettingsError> {
        let Some((found, best_first)) = (self.list)(kind, &self.config(kind)?) else { return Ok(()) };
        self.choices.insert(kind.into(), json!(found));
        if best_first && !found.is_empty() && !found.contains(&self.value(kind, "model")?) {
            let using = self.using();
            self.settings = keep(kind, &Map::from_iter([("model".to_string(), json!(found[0]))]), false, &self.store,
                                 &|line| (self.say)(line))?;
            self.settings.insert("use".into(), json!(using));
        }
        Ok(())
    }

    /// Hand the run a planner on `kind`; `signed`, the account just signed in as, goes in the same note.
    fn use_provider(&mut self, kind: &str, signed: &str) -> Result<(), SettingsError> {
        let missing = self.missing(kind)?;
        if !missing.is_empty() {
            let title = tr(&crate::providers::provider(kind, &self.store)?.map(|b| b.title).unwrap_or_default(), &[]);
            let line = if missing.iter().any(|m| m == "login") { tr("{provider} is not signed in", &[("provider", &title)]) }
                       else { tr("{provider}: {needs}", &[("provider", &title), ("needs", &self.needs(kind, &missing)?)]) };
            self.post(&line, "error");
            return Ok(());
        }
        let cfg = self.config(kind)?;
        if kind == "chatgpt" && signed.is_empty() && self.using() == kind && self.active_model == value(&cfg, "model") {
            if let Some(tune) = &self.tune {
                tune(preferences(&cfg));
                self.post("", "");
                return Ok(());
            }
        }
        let planner = match (self.make)(kind, &cfg) {
            Ok(p) => p,
            Err(why) => {
                self.post(&tr("Something went wrong: {error}", &[("error", &why)]), "error");
                return Ok(());
            }
        };
        self.settings = keep(kind, &Map::new(), true, &self.store, &|line| (self.say)(line))?;
        let said = name(kind, &self.config(kind)?, &self.store)?;
        self.active_model = value(&cfg, "model");
        (self.hand)(planner, &said);
        let note = if signed.is_empty() {
            tr("The model is now {name}, from the next request on", &[("name", &said)])
        } else {
            tr("Signed in as {email}. The model is now {name}; Pick a model in the menu changes it",
               &[("email", signed), ("name", &said)])
        };
        self.post(&note, "ok");
        Ok(())
    }

    // ------------------------------------------------------------------ signing in

    /// The ChatGPT sign-in, begun from the menu: the page opens in the browser on the desktop's machine, whose agent
    /// catches the answer and hands it on through the inbox ("signin").
    fn login(&mut self) {
        let Some(desk) = self.desk.clone() else { return };
        let begun = (self.plan.begin)(&self.plan_store)
            .and_then(|s| desk.sign_in(&s.url(), s.port(), chatgpt::CALLBACK).map(|_| s).map_err(|e| e.to_string()));
        match begun {
            Ok(s) => {
                self.signin = Some(s);
                self.post(&tr("Sign in to ChatGPT in the browser, allow it, then come back here", &[]), "wait");
            }
            Err(why) => {                        // the agent could not listen for the answer, or open the page
                self.signin = None;
                let why = if why.contains("in use") { format!("{why}; {}", chatgpt::PORT_HELD) } else { why };
                self.post(&sign_in_failed_line(&why), "error");
            }
        }
    }

    /// The sign-in's answer: the plan's models listed, the one kept (or the plan's first) used.
    fn signed(&mut self, query: &Cfg) -> Result<(), SettingsError> {
        let Some(s) = self.signin.take() else { return Ok(()) };
        let grant = match s.finish(query) {
            Ok(g) => g,
            Err(why) => {
                self.post(&sign_in_failed_line(&why), "error");
                return Ok(());
            }
        };
        let scoped = grant.get("scopes").and_then(Value::as_array)
            .is_some_and(|s| s.iter().any(|x| x.as_str() == Some(chatgpt::PLAN_SCOPE)));
        if !scoped {
            self.post(&tr("This sign-in did not allow this app to use the ChatGPT plan (it takes Plus or Pro, and agreeing \
                           on the consent page)", &[]), "error");
            return Ok(());
        }
        self.list_plan();
        let listed = self.choices_of("chatgpt");
        if self.value("chatgpt", "model")?.is_empty() && !listed.is_empty() {   // the plan's first, as it orders them
            let using = self.using();
            self.settings = keep("chatgpt", &Map::from_iter([("model".to_string(), json!(listed[0]))]), false, &self.store,
                                 &|line| (self.say)(line))?;
            self.settings.insert("use".into(), json!(using));
        }
        if self.value("chatgpt", "model")?.is_empty() {
            self.post(&tr("Signed in as {email}, but the plan lists no model to use", &[("email", &self.email.clone())]),
                      "error");
            return Ok(());
        }
        let who = if self.email.is_empty() { tr("your ChatGPT account", &[]) } else { self.email.clone() };
        self.use_provider("chatgpt", &who)
    }

    /// The signed-in plan's account and models, for the menu.
    fn list_plan(&mut self) {
        if !signed_in(&self.plan_store) {
            return;
        }
        self.email = read_secret(&self.plan_store).get("email").map(kalino_base::py::str_of).unwrap_or_default();
        match (self.plan.models)(&self.plan_store) {
            Ok(models) => {
                self.choices.insert("chatgpt".into(), json!(models));
            }
            Err(e) => (self.say)(&format!("the plan's models were not listed: {e}")),
        }
    }

    // ------------------------------------------------------------------ another terminal

    /// The provider in use by the settings file, with its settings; none when there is none. As it was known, while
    /// the file cannot be read (written by hand, half done).
    fn kept(&self) -> (String, Cfg) {
        let read = || -> Result<(String, Cfg), SettingsError> {
            let kind = use_of(&self.store)?;
            Ok(if catalog(&self.store)?.iter().any(|(k, _)| *k == kind) { (kind.clone(), saved(&kind, &self.store)?) }
               else { (String::new(), Cfg::new()) })
        };
        read().unwrap_or_else(|_| self.known.clone())
    }
}

impl<P: Clone> Providers<P> {
    /// Goes over to the provider in use by the settings file, when that is another one than it was, or has other
    /// settings now.
    pub fn catch_up(&mut self) -> Result<(), SettingsError> {
        let now = self.kept();
        if now == self.known {
            return Ok(());
        }
        self.known = now.clone();
        let using = self.using();
        self.settings = all_settings(&self.store)?;
        self.settings.insert("use".into(), json!(using));
        let (kind, _) = now;
        if !kind.is_empty() {
            if kind == "chatgpt" {
                if let Some(Value::Object(own)) = self.given.get_mut(&kind) {
                    own.retain(|k, _| matches!(k.as_str(), "reasoning" | "speed"));
                }
            } else {
                self.given.remove(&kind);
            }
            return self.use_provider(&kind, "");
        }
        self.settings.insert("use".into(), json!(""));
        self.given = Map::new();
        let Some((none, how)) = self.none.clone() else { return Ok(()) };
        (self.hand)(none, "");
        self.post(&tr("Logged out. To go on: {how}.", &[("how", &tr(&how, &[]))]), "wait");
        Ok(())
    }
}

fn hold<P>(menu: &Mutex<Providers<P>>) -> MutexGuard<'_, Providers<P>> {
    menu.lock().unwrap_or_else(|e| e.into_inner())
}

/// The menu beside a run, until `over`: its inbox read on a thread of its own (one change at a time: the menu's, or
/// another terminal's), and when it is following, the settings file looked at on another. Nothing where the desktop
/// has no menu to read.
pub fn beside<P: Clone + Send + 'static>(menu: Arc<Mutex<Providers<P>>>, over: Arc<AtomicBool>) {
    let (m, o) = (menu.clone(), over.clone());
    let _ = std::thread::Builder::new().name("menu".into()).spawn(move || read_inbox(&m, &o));
    if hold(&menu).none.is_some() {
        let _ = std::thread::Builder::new().name("menu-follows".into()).spawn(move || follow(&menu, &over));
    }
}

fn read_inbox<P: Clone>(menu: &Mutex<Providers<P>>, over: &AtomicBool) {
    let Some(desk) = hold(menu).desk.clone().filter(|d| d.serves("inbox")) else { return };
    let mut seq = match desk.inbox(-1) {
        Ok(Some((seq, _))) => seq,
        Ok(None) => return,                      // an agent without a menu to read
        Err(e) => {
            (hold(menu).say)(&format!("cannot read the menu: {e}"));
            return;
        }
    };
    {
        let mut m = hold(menu);
        m.list_plan();
        let listed = match m.value("server", "url") {
            Ok(url) if !url.is_empty() => m.list_models("server"),     // its models, to pick from in the menu
            _ => Ok(()),
        };
        if let Err(e) = listed {
            (m.say)(&e.0);
        }
        m.show();
    }
    while !over.load(Ordering::SeqCst) {
        let (next, events) = match desk.inbox(seq) {
            Ok(Some(got)) => got,
            Ok(None) => return,
            Err(_) => {                          // the agent went away for a moment (a restart): read on
                std::thread::sleep(Duration::from_secs_f64(INBOX_AGAIN));
                continue;
            }
        };
        seq = next;
        for e in events {
            hold(menu).take(&e);
        }
    }
}

fn follow<P: Clone>(menu: &Mutex<Providers<P>>, over: &AtomicBool) {
    let mut seen = None;
    while !over.load(Ordering::SeqCst) {
        let store = hold(menu).store.clone();
        let now = std::fs::metadata(&store).and_then(|m| m.modified()).ok();
        if now != seen {
            seen = now;
            let mut m = hold(menu);
            if let Err(why) = m.catch_up() {
                (m.say)(&why.0);
            }
        }
        std::thread::sleep(Duration::from_secs_f64(FOLLOWS));
    }
}
