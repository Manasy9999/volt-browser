//! Volet IA d'une fenêtre : catalogue des fournisseurs, conversations, état enregistré (ai.json), messages de la page
//! du volet, géométrie (largeur affichée, rectangle du volet, emplacements des vues de site), création des vues (page
//! du volet : make_view ; sites : make_conv ; raccourcis des deux : conv_keys, conv_key) et leur affichage (render,
//! place, show).

use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use wry::WebView;

use crate::lang;

/// Page du volet (onglets de conversations, choix d'un fournisseur, tchat Ollama) ; `lang::ui` y pose la langue.
pub const HTML: &str = include_str!("ai.html");
pub const OLLAMA: &str = "ollama";
pub const WIDTH: u32 = 420; // largeur par défaut du volet (px logiques)
pub const MIN_W: f64 = 320.0; // largeur minimale
pub const PAGE_MIN: f64 = 360.0; // la page garde au moins cette largeur à gauche du volet

/// Fournisseur proposé par « + ». `url` vide : tchat dessiné par Volt (Ollama) ; sinon le site, ouvert dans une vue.
pub struct Provider {
    pub key: &'static str,
    pub name: &'static str, // traduit à l'affichage : les noms de marque restent, « Artefacts » change
    pub url: &'static str,
    pub group: u8, // 0 : « Discuter », 1 : « Local et code en ligne »
}

pub const PROVIDERS: &[Provider] = &[
    Provider { key: "claude", name: "Claude", url: "https://claude.ai/new", group: 0 },
    Provider { key: "chatgpt", name: "ChatGPT", url: "https://chatgpt.com/", group: 0 },
    Provider { key: "gemini", name: "Gemini", url: "https://gemini.google.com/app", group: 0 },
    Provider { key: "lechat", name: "Le Chat", url: "https://chat.mistral.ai/chat", group: 0 },
    Provider { key: "perplexity", name: "Perplexity", url: "https://www.perplexity.ai/", group: 0 },
    // copilot.microsoft.com répond 301 vers copilot.com (relevé du 28/11)
    Provider { key: "copilot", name: "Copilot", url: "https://copilot.com/", group: 0 },
    Provider { key: "deepseek", name: "DeepSeek", url: "https://chat.deepseek.com/", group: 0 },
    Provider { key: "grok", name: "Grok", url: "https://grok.com/", group: 0 },
    Provider { key: OLLAMA, name: "Ollama", url: "", group: 1 },
    Provider { key: "codex", name: "Codex", url: "https://chatgpt.com/codex/", group: 1 }, // sans la barre finale : une redirection de plus
    Provider { key: "claudecode", name: "Claude Code", url: "https://claude.ai/code", group: 1 },
    // galerie des artefacts Claude de l'utilisateur (connexion requise) : un artefact s'ouvre dans la même vue
    Provider { key: "artifacts", name: "Artefacts", url: "https://claude.ai/code/artifacts", group: 1 },
];

pub fn provider(key: &str) -> Option<&'static Provider> {
    PROVIDERS.iter().find(|p| p.key == key)
}

/// Message d'une conversation Ollama ; `role` : "user" ou "assistant".
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Msg {
    pub role: String,
    pub content: String,
}

/// Conversation telle qu'enregistrée dans ai.json.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct SavedConv {
    pub provider: String,
    pub title: String,
    pub url: String,
    pub model: String,
    pub msgs: Vec<Msg>,
}

/// Contenu de ai.json. `active`/`second` : rang dans `convs` ; `second` sert si `split`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct Saved {
    pub open: bool,
    pub width: u32,
    pub wide: bool,
    pub split: bool,
    pub active: usize,
    pub second: usize,
    pub convs: Vec<SavedConv>,
}

impl Default for Saved {
    fn default() -> Self {
        Saved { open: false, width: WIDTH, wide: false, split: false, active: 0, second: 0, convs: vec![] }
    }
}

/// Conversation ouverte. `id` est pris au compteur des onglets : jamais celui d'un onglet, dans aucune fenêtre.
pub struct Conv {
    pub id: u32,
    pub provider: String,
    pub title: String,
    pub url: String,                   // page affichée (site) : on y revient au lancement suivant
    pub model: String,                 // Ollama : modèle choisi ("" : le plus petit installé, choisi par ai.html)
    pub msgs: Vec<Msg>,                // Ollama : l'échange
    pub wv: Option<WebView>,           // site : vue créée au premier affichage
    pub stop: Option<Arc<AtomicBool>>, // Ollama : réponse en cours (mettre à true l'arrête)
    pub bg: Option<Instant>,           // site : Ctrl+clic ou clic molette sur un lien à cet instant (onglet ouvert en arrière-plan)
}

impl Conv {
    /// Site d'IA, montré dans une vue WebView2 (et non un tchat dessiné par Volt).
    pub fn site(&self) -> bool {
        provider(&self.provider).is_some_and(|p| !p.url.is_empty())
    }

    /// Une réponse d'Ollama arrive.
    pub fn busy(&self) -> bool {
        self.stop.is_some()
    }
}

// Conversation détruite avec son volet (fenêtre fermée, ou vidée par un déplacement d'onglet) : sa réponse Ollama
// s'arrête, sinon le modèle calculerait jusqu'au bout pour une page qui n'existe plus. `close` l'a déjà fait : sans effet.
impl Drop for Conv {
    fn drop(&mut self) {
        if let Some(s) = &self.stop {
            s.store(true, Ordering::Relaxed);
        }
    }
}

/// Évènement d'une vue de site (routé comme ceux d'un onglet, par l'identifiant de la conversation).
pub enum ConvEv {
    Title(String),
    Url(String),
    Find, // Ctrl+F tapé dans la conversation : la recherche du moteur sur sa page, jamais sur l'onglet affiché
    Key(String), // raccourci de Volt (`conv_key`) tapé dans la conversation : pris seulement si elle est à l'écran (`Panel::on_screen`)
}

/// Emplacement d'une vue de site dans la page du volet, en retraits depuis ses bords (px CSS = px logiques) :
/// gauche, haut, droite, bas. Des retraits restent justes quand la largeur change (glisser le bord).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Slot {
    pub id: u32,
    pub l: f64,
    pub t: f64,
    pub r: f64,
    pub b: f64,
}

/// Volet d'une fenêtre, échangé par `swap_win!` comme le reste de l'état d'une fenêtre.
pub struct Panel {
    pub view: Option<WebView>, // page du volet, créée à la première ouverture
    pub convs: Vec<Conv>,
    pub active: u32, // conversation montrée (en haut si « deux à la fois »), 0 : aucune
    pub second: u32, // conversation du bas, 0 : aucune
    pub split: bool,
    pub open: bool,
    pub width: u32,       // largeur choisie
    pub wide: bool,       // « élargir » : au moins 60 % de la fenêtre
    pub slots: Vec<Slot>, // envoyés par la page du volet
    pub theme: String,    // variables CSS de l'interface : "--a:#9b5cff;--bg:…"
}

impl Default for Panel {
    fn default() -> Self {
        Panel { view: None, convs: vec![], active: 0, second: 0, split: false, open: false, width: WIDTH, wide: false, slots: vec![], theme: String::new() }
    }
}

impl Panel {
    /// Volet rouvert : identifiants neufs pris à `next_id`, fournisseurs disparus du catalogue écartés, vues pas encore créées.
    pub fn from_saved(s: Saved, next_id: &mut u32) -> Panel {
        // largeur nulle (fichier retouché) : le volet serait ouvert mais invisible pour toujours
        let mut p = Panel { open: s.open, width: s.width.max(MIN_W as u32), wide: s.wide, split: s.split, ..Panel::default() };
        for (i, c) in s.convs.into_iter().enumerate() {
            let Some(pr) = provider(&c.provider) else { continue };
            *next_id += 1;
            if i == s.active {
                p.active = *next_id;
            }
            if i == s.second {
                p.second = *next_id;
            }
            // fichier ancien, partiel ou retouché : titre et adresse du catalogue. Seul un site rouvre sa page, en https,
            // et jamais la page de refus de Google : la connexion reprend du début
            let title = if c.title.is_empty() { lang::t(pr.name) } else { c.title };
            let url = if !pr.url.is_empty() && c.url.starts_with("https://") && !refused(&c.url) { c.url } else { pr.url.to_string() };
            p.convs.push(Conv { id: *next_id, provider: c.provider, title, url, model: c.model, msgs: c.msgs, wv: None, stop: None, bg: None });
        }
        p.fix();
        p
    }

    /// État à enregistrer : un site garde son adresse, Ollama son modèle et son échange.
    pub fn to_saved(&self) -> Saved {
        let rank = |id: u32| self.convs.iter().position(|c| c.id == id).unwrap_or(0);
        Saved {
            open: self.open,
            width: self.width,
            wide: self.wide,
            split: self.split,
            active: rank(self.active),
            second: rank(self.second),
            // Volt fermé pendant une réponse d'Ollama, avant son premier mot : la réponse encore vide n'est pas gardée
            // (Ev::AiDone, qui la retire, ne viendra plus), sinon la question suivante la renverrait à Ollama
            convs: self.convs.iter().map(|c| SavedConv { provider: c.provider.clone(), title: c.title.clone(), url: c.url.clone(), model: c.model.clone(), msgs: c.msgs.iter().filter(|m| !(m.role == "assistant" && m.content.is_empty())).cloned().collect() }).collect(),
        }
    }

    pub fn has(&self, id: u32) -> bool {
        self.get(id).is_some()
    }

    pub fn get(&self, id: u32) -> Option<&Conv> {
        self.convs.iter().find(|c| c.id == id)
    }

    pub fn get_mut(&mut self, id: u32) -> Option<&mut Conv> {
        self.convs.iter_mut().find(|c| c.id == id)
    }

    /// Nouvelle conversation, montrée tout de suite ; None : fournisseur inconnu (aucun identifiant pris).
    pub fn add(&mut self, key: &str, next_id: &mut u32) -> Option<u32> {
        let p = provider(key)?;
        *next_id += 1;
        self.convs.push(Conv { id: *next_id, provider: p.key.into(), title: lang::t(p.name), url: p.url.into(), model: String::new(), msgs: vec![], wv: None, stop: None, bg: None });
        self.active = *next_id;
        Some(*next_id)
    }

    /// `id` passe en haut ; si c'était celle du bas, les deux s'échangent.
    pub fn show(&mut self, id: u32) {
        if !self.has(id) || id == self.active {
            return;
        }
        if id == self.second {
            self.second = self.active;
        }
        self.active = id;
    }

    /// Retire `id` et la rend (l'appelant détruit sa vue) ; sa réponse Ollama en cours est arrêtée. Celle du bas monte si
    /// c'était celle du haut, sinon la dernière restante ; « deux à la fois » s'éteint s'il n'en reste pas deux.
    pub fn close(&mut self, id: u32) -> Option<Conv> {
        let i = self.convs.iter().position(|c| c.id == id)?;
        let c = self.convs.remove(i);
        if let Some(stop) = &c.stop {
            stop.store(true, Ordering::Relaxed);
        }
        if id == self.active && self.second != 0 {
            self.active = std::mem::take(&mut self.second);
        }
        self.fix();
        Some(c)
    }

    /// « Deux à la fois » : il en faut deux ; en bas, la plus récente après celle du haut.
    pub fn toggle_split(&mut self) {
        self.split = !self.split;
        self.second = 0;
        self.fix();
    }

    /// Remet `active`, `second` et `split` d'aplomb après un changement de la liste.
    fn fix(&mut self) {
        if !self.has(self.active) {
            self.active = self.convs.last().map_or(0, |c| c.id);
        }
        if self.split && (self.second == self.active || !self.has(self.second)) {
            self.second = self.convs.iter().rev().find(|c| c.id != self.active).map_or(0, |c| c.id);
        }
        if !self.split || self.second == 0 {
            (self.split, self.second) = (false, 0);
        }
    }

    /// Conversations montrées : [active] ou [active, second] ; vide si aucune.
    pub fn shown(&self) -> Vec<u32> {
        [self.active, if self.split { self.second } else { 0 }].into_iter().filter(|&id| id != 0).collect()
    }

    /// Conversation à l'écran : volet affiché (`on`), conversation montrée et placée dans son emplacement. Seule elle peut
    /// avoir le clavier, ou celle qui va l'être : `Cmd::New` et `Cmd::Show` le lui donnent avant que la page du volet
    /// envoie son emplacement (une image plus tard), et un raccourci tapé entre-temps est écarté. Un raccourci ou un
    /// Ctrl+F d'une autre vient de sa page, pas de l'utilisateur.
    pub fn on_screen(&self, id: u32, on: bool) -> bool {
        on && self.shown().contains(&id) && self.slots.iter().any(|s| s.id == id)
    }

    /// Largeur demandée : la largeur choisie, ou au moins 60 % de la fenêtre avec « élargir ».
    pub fn wanted(&self, win_w: f64) -> f64 {
        if self.wide { (self.width as f64).max(0.6 * win_w) } else { self.width as f64 }
    }

    /// Donnée de `render(…)` dans ai.html.
    pub fn state(&self) -> Value {
        // said : l'échange n'est pas vide, dit aussi d'une conversation cachée (sa croix demande alors un 2e geste, ai.html)
        let convs: Vec<Value> = self.convs.iter().map(|c| json!({"id": c.id, "p": c.provider, "title": c.title, "url": c.url, "busy": c.busy(), "model": c.model, "refused": refused(&c.url), "said": !c.msgs.is_empty()})).collect();
        let providers: Vec<Value> = PROVIDERS.iter().map(|p| json!({"key": p.key, "name": lang::t(p.name), "url": p.url, "group": p.group})).collect();
        // échanges des seules conversations Ollama montrées : la page n'a rien d'autre à dessiner
        let msgs: serde_json::Map<String, Value> = self.shown().into_iter().filter_map(|id| self.get(id)).filter(|c| c.provider == OLLAMA).map(|c| (c.id.to_string(), json!(c.msgs))).collect();
        json!({"open": self.open, "active": self.active, "second": self.second, "split": self.split, "wide": self.wide, "convs": convs, "providers": providers, "msgs": msgs})
    }
}

/// Google refuse ses connexions dans un navigateur intégré, WebView2 compris (doc WebView2, octobre 2026) : la
/// conversation est arrivée sur sa page de refus, ou sur l'erreur `disallowed_useragent`, chez Google seulement (une
/// recherche ou un lien ailleurs peut porter ce mot).
pub fn refused(url: &str) -> bool {
    url.strip_prefix("https://accounts.google.com/").is_some_and(|p| p.starts_with("v3/signin/rejected") || p.contains("disallowed_useragent"))
}

/// Largeur affichée pour la largeur demandée `w` (0 : fermé) et la place `avail` entre les bords de la fenêtre : la
/// page garde PAGE_MIN, le volet jamais moins de MIN_W. `min` puis `max` : `clamp` paniquerait dans une fenêtre étroite.
pub fn effective(w: f64, avail: f64) -> f64 {
    if w <= 0.0 { 0.0 } else { w.min(avail - PAGE_MIN).max(MIN_W) }
}

/// (x, y, l, h) du volet dans la fenêtre : contre le bord droit (bordure `b` déduite), de `top` jusqu'en bas.
pub fn rect(sw: f64, sh: f64, b: f64, top: f64, w: f64) -> (f64, f64, f64, f64) {
    (sw - b - w, top, w, (sh - top - b).max(0.0))
}

/// Région de l'interface étendue de `h` px par-dessus la page (0 : refermée) : None, aucune ; Some(left), la bande
/// des barres et le rectangle `r` envoyé par l'interface s'il y en a un (`menu` : menu de la barre d'adresse, fenêtre
/// des favoris ou des téléchargements, notif de téléchargement), plus tout ce qui est à gauche du volet (largeur `aw`,
/// 0 : fermé) si `left`. Ce qu'elle dessine sans rectangle (nouvel onglet, réglages ou tiroir : `whole` ; liste de
/// suggestions) s'effacerait découpé : seule la colonne du volet ouvert lui est retirée, que seul ce rectangle peut
/// recouvrir.
pub fn cut(h: u32, aw: f64, whole: bool, menu: bool) -> Option<bool> {
    let left = whole || !menu;
    if h == 0 || (aw == 0.0 && left) { None } else { Some(aw > 0.0 && left) }
}

/// Rectangle d'une vue de site : l'emplacement `s` dans le volet `panel` (x, y, l, h).
pub fn slot_rect(panel: (f64, f64, f64, f64), s: &Slot) -> (f64, f64, f64, f64) {
    let (x, y, w, h) = panel;
    (x + s.l, y + s.t, (w - s.l - s.r).max(0.0), (h - s.t - s.b).max(0.0))
}

/// Identifiant envoyé par la page : entier > 0 qui tient dans un u32.
fn id(v: &Value) -> Option<u32> {
    u32::try_from(v.as_u64()?).ok().filter(|&n| n > 0)
}

/// Nombre envoyé par la page : fini, borné à [0, 10 000]. Un retrait négatif (arrondi de la page) devient 0 : la vue
/// reste dans le volet au lieu de disparaître.
fn num(v: &Value) -> Option<f64> {
    v.as_f64().filter(|x| x.is_finite()).map(|x| x.clamp(0.0, 10_000.0))
}

/// Emplacements envoyés par la page : deux au plus (sinon aucun) ; une entrée mal formée est écartée.
pub fn parse_slots(v: &Value) -> Vec<Slot> {
    let Some(a) = v.as_array().filter(|a| a.len() <= 2) else { return vec![] };
    a.iter().filter_map(|s| Some(Slot { id: id(&s["id"])?, l: num(&s["l"])?, t: num(&s["t"])?, r: num(&s["r"])?, b: num(&s["b"])? })).collect()
}

/// Message de la page du volet (`window.ipc.postMessage(JSON.stringify({cmd:…}))`).
#[derive(Debug, PartialEq)]
pub enum Cmd {
    Ready,            // page prête : thème, puis rendu
    New(String),      // nouvelle conversation chez ce fournisseur
    Show(u32),        // conversation montrée
    Close(u32),       // conversation fermée
    Split,            // « deux à la fois »
    Wide,             // « élargir »
    Hide,             // fermer le volet
    Width(f64, bool), // largeur glissée ; vrai : bord relâché
    Slots(Vec<Slot>), // emplacements des vues de site
    Models,           // modèles d'Ollama
    Send { id: u32, text: String, model: String, think: Option<bool> }, // question à Ollama ; `think` None : modèle qui ne réfléchit pas
    Stop(u32),        // arrêter la réponse
    Tab(u32),         // page de la conversation dans un onglet de Volt
    GetOllama,        // page de téléchargement d'Ollama dans un onglet
}

/// Longueur maximale d'une question à Ollama (caractères) : `parse` refuse au-delà, et la zone de saisie d'ai.html
/// (`maxLength`) n'en laisse pas taper plus.
const ASK_MAX: usize = 100_000;

/// Message de la page du volet ; None : inconnu ou mal formé, rien n'est deviné. Sauf pour « slots » : un emplacement
/// illisible y est écarté (`parse_slots`), et sans liste lisible il n'en reste aucun (vues de site cachées).
pub fn parse(v: &Value) -> Option<Cmd> {
    let text = |k: &str, max: usize| v[k].as_str().filter(|s| s.chars().count() <= max).map(str::to_string);
    Some(match v["cmd"].as_str()? {
        "ready" => Cmd::Ready,
        "new" => Cmd::New(text("p", 32)?),
        "show" => Cmd::Show(id(&v["id"])?),
        "close" => Cmd::Close(id(&v["id"])?),
        "split" => Cmd::Split,
        "wide" => Cmd::Wide,
        "hide" => Cmd::Hide,
        "width" => Cmd::Width(num(&v["w"])?, v["end"].as_bool()?),
        "slots" => Cmd::Slots(parse_slots(&v["s"])),
        "models" => Cmd::Models,
        "send" => Cmd::Send {
            id: id(&v["id"])?,
            text: text("text", ASK_MAX)?,
            model: text("m", 200)?,
            think: match &v["think"] {
                Value::Null => None, // absent
                t => Some(t.as_bool()?),
            },
        },
        "stop" => Cmd::Stop(id(&v["id"])?),
        "tab" => Cmd::Tab(id(&v["id"])?),
        "get_ollama" => Cmd::GetOllama,
        _ => return None,
    })
}

/// ai.json du dossier de données ; absent ou illisible : état par défaut (un fichier illisible est gardé en .bak).
pub fn load(dir: &Path) -> Saved {
    crate::load(&dir.join("ai.json"))
}

/// Écrit ai.json dans un fichier temporaire puis le renomme : un arrêt en pleine écriture laisse l'ancien intact.
pub fn save(dir: &Path, s: &Saved) {
    let tmp = dir.join("ai.json.tmp");
    if serde_json::to_vec(s).is_ok_and(|b| fs::write(&tmp, b).is_ok()) {
        let _ = fs::rename(&tmp, dir.join("ai.json"));
    }
}

/// Page du volet (ai.html), de confiance comme l'interface : ses messages arrivent en `Ev::Ai`, les raccourcis de Volt
/// en `Ev::Key` (ceux du volet : `conv_key`), et un lien ne la fait jamais partir (il s'ouvre dans un onglet). Mêmes
/// options du moteur que toutes les vues (wry exige le même environnement partout), sans le dossier des extensions, que
/// seule l'interface charge.
pub fn make_view(win: &tao::window::Window, ctx: &mut wry::WebContext, proxy: &tao::event_loop::EventLoopProxy<crate::Ev>, args: &str) -> wry::WebView {
    use crate::{Ev, Src};
    use wry::WebViewBuilderExtWindows;
    let (p, pn, pf, wid) = (proxy.clone(), proxy.clone(), proxy.clone(), win.id());
    let view = wry::WebViewBuilder::new_with_web_context(ctx)
        .with_html(crate::lang::ui(HTML, ""))
        .with_initialization_script(conv_keys())
        .with_navigation_handler(move |u| match crate::defaults::msg_url(&u) {
            Some(u) => {
                let _ = pn.send_event(Ev::Open(None, u));
                false
            }
            None => true,
        })
        .with_additional_browser_args(args)
        .with_background_color(crate::LOADING_BG)
        // cachée et sans le clavier à sa naissance : `layout` l'affiche à sa place, la page garde la frappe
        .with_visible(false)
        .with_focused(false)
        .with_browser_extensions_enabled(true)
        .with_ipc_handler(move |r| {
            let b = r.body().clone();
            let _ = p.send_event(if conv_key(&b) { Ev::Key(Src::Win(wid), b) } else { Ev::Ai(wid, b) });
        })
        .build_as_child(win)
        .expect("volet IA");
    crate::audio::watch_f11(&view, move || {
        let _ = pf.send_event(Ev::Key(Src::Win(wid), "f11".into()));
    });
    view
}

/// Redessine la page du volet : onglets de conversations, emplacements des sites, tchats d'Ollama.
pub fn render(p: &Panel) {
    if let Some(view) = &p.view {
        let _ = view.evaluate_script(&format!("render({})", p.state()));
    }
}

/// Bornes de la page du volet (`r` : son rectangle dans la fenêtre, px logiques) et des vues de site qui ont un
/// emplacement ; les autres gardent les leurs, cachées.
pub fn place(p: &Panel, r: (f64, f64, f64, f64)) {
    let bounds = |(x, y, w, h): (f64, f64, f64, f64)| wry::Rect { position: wry::dpi::LogicalPosition::new(x, y).into(), size: wry::dpi::LogicalSize::new(w.max(0.0), h.max(0.0)).into() };
    if let Some(view) = &p.view {
        let _ = view.set_bounds(bounds(r));
    }
    for s in &p.slots {
        if let Some(w) = p.get(s.id).and_then(|c| c.wv.as_ref()) {
            let _ = w.set_bounds(bounds(slot_rect(r, s)));
        }
    }
}

/// Montre (`on`) ou cache le volet : sa page, et chaque vue de site dont la conversation est montrée et a son
/// emplacement. Ce qui est caché passe en mémoire basse : le moteur rend une partie de sa mémoire.
pub fn show(p: &Panel, on: bool) {
    use wry::{MemoryUsageLevel, WebViewExtWindows};
    let level = |v: bool| if v { MemoryUsageLevel::Normal } else { MemoryUsageLevel::Low };
    if let Some(view) = &p.view {
        let _ = view.set_visible(on);
        let _ = view.set_memory_usage_level(level(on));
    }
    for c in &p.convs {
        let Some(w) = &c.wv else { continue };
        let vis = p.on_screen(c.id, on);
        let _ = w.set_visible(vis);
        let _ = w.set_memory_usage_level(level(vis));
    }
}

/// Raccourcis des onglets refusés au volet, à sa page comme à ses conversations de site : Ctrl+W et Ctrl+D agiraient sur
/// l'onglet affiché (le fermer, le mettre en favori ou l'en retirer) pendant qu'on tape dans le volet.
const CONV_OFF: [&str; 2] = ["cw", "cd"];

/// Script de touches du volet (sa page et ses conversations de site) : celui des onglets, sans ceux de `CONV_OFF`.
pub fn conv_keys() -> String {
    CONV_OFF.iter().fold(crate::KEY_JS.to_string(), |js, k| js.replacen(&format!("'{k}',"), "", 1))
}

/// Message d'une vue du volet que Volt prend pour un de ses raccourcis (`Ev::Key`, par `ConvEv::Key` pour une
/// conversation) : une touche de `KEYS`, hors `CONV_OFF` et hors Ctrl+F, qui chercherait dans l'onglet affiché (une
/// conversation cherche dans sa page, la page du volet nulle part).
fn conv_key(b: &str) -> bool {
    b != "cf" && !CONV_OFF.contains(&b) && crate::KEYS.contains(&b)
}

/// Vue d'un site du volet (Claude, ChatGPT…), comme un onglet : même profil (une connexion faite dans un onglet sert ici,
/// et l'inverse), mêmes options du moteur. Sans les scripts de Volt pour les pages (mots de passe, cartes, bandeaux), sans
/// plein écran (une vidéo cacherait le volet) ; née cachée et sans le clavier, `layout` la montre dans son emplacement.
pub fn make_conv(win: &tao::window::Window, ctx: &mut wry::WebContext, proxy: &tao::event_loop::EventLoopProxy<crate::Ev>, args: &str, id: u32, url: &str, dark: bool) -> wry::WebView {
    use crate::{Ev, Src};
    use wry::WebViewBuilderExtWindows;
    let (pt, pl, wid) = (proxy.clone(), proxy.clone(), win.id());
    let wv = wry::WebViewBuilder::new_with_web_context(ctx)
        .with_additional_browser_args(args)
        .with_background_color(crate::LOADING_BG)
        .with_visible(false)
        .with_focused(false)
        .with_browser_extensions_enabled(true)
        .with_devtools(true)
        .with_theme(if dark { wry::Theme::Dark } else { wry::Theme::Auto })
        .with_hotkeys_zoom(true)
        .with_initialization_script(conv_keys())
        .with_initialization_script(crate::BG_JS) // Ctrl+clic ou clic molette sur un lien : onglet en arrière-plan, comme depuis un onglet
        .with_document_title_changed_handler(move |t| {
            let _ = pt.send_event(Ev::Conv(id, ConvEv::Title(t)));
        })
        .with_on_page_load_handler(move |e, u| {
            if matches!(e, wry::PageLoadEvent::Finished) {
                let _ = pl.send_event(Ev::Conv(id, ConvEv::Url(u)));
            }
        })
        // gestionnaire vide : il fait exister `window.ipc` dans la page ; les messages sont lus par audio::watch_messages
        .with_ipc_handler(|_| {})
        .build_as_child(win)
        .expect("conversation du volet");
    crate::engine_forms(&wv);
    crate::audio::engine_defaults(&wv);
    // la page n'est pas de confiance : seuls passent les raccourcis du volet, son Ctrl+F (la recherche sur cette page) et
    // le signal de BG_JS. Raccourcis et Ctrl+F vont à Ev::Conv, qui écarte ceux d'une conversation cachée (simulés)
    let p = proxy.clone();
    crate::audio::watch_messages(&wv, move |b| {
        let e = match b.as_str() {
            "cf" => Ev::Conv(id, ConvEv::Find),
            "bg" => Ev::Bg(id),
            k if conv_key(k) => Ev::Conv(id, ConvEv::Key(b.clone())),
            _ => return,
        };
        let _ = p.send_event(e);
    });
    // un lien cliqué part dans un onglet de Volt ; une fenêtre ouverte par un script sans geste, nulle part
    let p = proxy.clone();
    crate::audio::watch_new_window_login(&wv, move |u, user| {
        if user {
            let _ = p.send_event(Ev::Open(Some(id), u));
        }
    });
    let (p, pa) = (proxy.clone(), proxy.clone());
    crate::dl::watch(&wv, move |note| {
        let _ = p.send_event(Ev::Dls); // d'abord la liste à jour, la notif y lit son fichier
        if let Some(n) = note {
            let _ = p.send_event(Ev::DlNote(id, n));
        }
    }, move || {
        let _ = pa.send_event(Ev::DlAsk(id));
    });
    let p = proxy.clone();
    crate::audio::watch_f11(&wv, move || {
        let _ = p.send_event(Ev::Key(Src::Win(wid), "f11".into()));
    });
    let p = proxy.clone();
    crate::watch_url(&wv, move |u| {
        let _ = p.send_event(Ev::Conv(id, ConvEv::Url(u)));
    });
    let _ = wv.load_url(url);
    wv
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Le volet revient tel quel par ai.json : conversations de site sur leur adresse, échange d'Ollama, réglages du
    /// volet ; identifiants neufs pris au compteur des onglets, aucune vue ni réponse en cours.
    #[test]
    fn the_panel_comes_back_at_the_next_launch() {
        // pas le dossier de `ai_json_on_disk` : les tests tournent en même temps, dans le même processus
        let dir = std::env::temp_dir().join(format!("volt-ai-retour-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let s = Saved {
            open: true,
            width: 500,
            wide: false,
            split: true,
            active: 1,
            second: 0,
            convs: vec![
                SavedConv { provider: "claude".into(), title: "Résumé du livre".into(), url: "https://claude.ai/chat/abc".into(), ..Default::default() },
                SavedConv {
                    provider: OLLAMA.into(),
                    title: "Salut".into(),
                    model: "qwen3.5:4b".into(),
                    msgs: vec![Msg { role: "user".into(), content: "Salut".into() }, Msg { role: "assistant".into(), content: "Bonjour !".into() }],
                    ..Default::default()
                },
            ],
        };
        save(&dir, &s);
        let mut next_id = 10; // le dernier onglet du démarrage
        let p = Panel::from_saved(load(&dir), &mut next_id);
        let ids: Vec<u32> = p.convs.iter().map(|c| c.id).collect();
        assert!(ids.len() == 2 && ids[0] > 10 && ids[1] > ids[0] && next_id == ids[1], "{ids:?} {next_id}");
        assert!(p.view.is_none() && p.convs.iter().all(|c| c.wv.is_none() && c.stop.is_none()));
        assert_eq!(p.to_saved(), s);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Ctrl+W et Ctrl+D tapés dans le volet (sa page ou une conversation de site) restent à sa page : ils fermeraient
    /// l'onglet affiché, ou le mettraient en favori (ou l'en retireraient). Ctrl+F reste au script de touches mais n'est
    /// jamais un raccourci de Volt : il chercherait dans l'onglet (une conversation cherche dans sa page). Les autres
    /// raccourcis sont ceux des onglets, et le script de touches n'a changé que là. Les deux vues filtrent par `conv_key` ;
    /// une conversation envoie les siens par `ConvEv::Key`, pris seulement si elle est à l'écran (voir `on_screen`).
    #[test]
    fn the_panel_never_sends_ctrl_w_d_or_f_to_the_tab() {
        let keys = |js: &str| -> Vec<String> { js.split_once('[').unwrap().1.split_once(']').unwrap().0.split(',').map(|k| k.trim_matches('\'').to_string()).collect() };
        assert_eq!(keys(crate::KEY_JS), crate::KEYS.map(String::from).to_vec(), "KEY_JS et KEYS doivent porter la même liste");
        let js = conv_keys();
        assert_eq!(keys(&js), crate::KEYS.iter().filter(|k| !matches!(**k, "cw" | "cd")).map(|k| k.to_string()).collect::<Vec<_>>());
        assert_eq!(js.len() + "'cw','cd',".len(), crate::KEY_JS.len());
        // filtre des messages : ni Ctrl+W, ni Ctrl+D, ni Ctrl+F, ni rien hors de KEYS (F11 vient du moteur, jamais d'une page)
        for b in ["cw", "cd", "cf", "bg", "f11", "pw:form", "CT", "", r#"{"cmd":"ready"}"#] {
            assert!(!conv_key(b), "{b}");
        }
        for k in crate::KEYS.iter().filter(|k| !matches!(**k, "cw" | "cd" | "cf")) {
            assert!(conv_key(k), "{k}");
        }
    }

    /// Volet sans vue (un test ne crée jamais de WebView) qui a ces conversations ; la dernière est montrée.
    fn panel(keys: &[&str], next_id: &mut u32) -> Panel {
        let mut p = Panel::default();
        for k in keys {
            p.add(k, next_id).unwrap();
        }
        p
    }

    fn msg(role: &str, content: &str) -> Msg {
        Msg { role: role.into(), content: content.into() }
    }

    #[test]
    fn catalog_is_consistent() {
        let keys: Vec<&str> = PROVIDERS.iter().map(|p| p.key).collect();
        assert_eq!(keys, ["claude", "chatgpt", "gemini", "lechat", "perplexity", "copilot", "deepseek", "grok", "ollama", "codex", "claudecode", "artifacts"]);
        for (i, p) in PROVIDERS.iter().enumerate() {
            assert_eq!(PROVIDERS.iter().filter(|q| q.key == p.key).count(), 1, "clé « {} » en double", p.key);
            assert_eq!(provider(p.key).map(|q| q.url), Some(p.url));
            assert!(!p.name.is_empty() && p.key.len() <= 32, "{}", p.key); // 32 : borne de `parse` pour « new »
            assert_eq!(p.group, if i < 8 { 0 } else { 1 }, "{}", p.key); // les 8 sites de tchat, puis local et code
            // seul Ollama est dessiné par Volt ; tout le reste est un site en https
            assert!(if p.key == OLLAMA { p.url.is_empty() } else { p.url.starts_with("https://") }, "{}", p.key);
        }
        assert!(provider("bard").is_none() && provider("").is_none());
        assert!(crate::lang::missing("Artefacts").is_empty(), "« Artefacts » sans traduction");
    }

    #[test]
    fn adding_and_showing() {
        let mut next = 7; // compteur partagé avec les onglets : 7 identifiants déjà pris
        let mut p = Panel::default();
        assert!(!p.open && p.width == WIDTH && p.view.is_none() && p.shown().is_empty());
        assert_eq!(p.add("bard", &mut next), None);
        assert_eq!(next, 7); // fournisseur inconnu : aucun identifiant pris
        assert_eq!(p.add("claude", &mut next), Some(8));
        assert_eq!(p.add(OLLAMA, &mut next), Some(9));
        assert_eq!((next, p.active, p.shown()), (9, 9, vec![9])); // la nouvelle est montrée
        let c = p.get(8).unwrap();
        assert_eq!((c.title.as_str(), c.url.as_str(), c.site(), c.busy()), ("Claude", "https://claude.ai/new", true, false));
        assert!(c.wv.is_none() && c.stop.is_none());
        let o = p.get(9).unwrap();
        assert!(!o.site() && o.url.is_empty() && o.model.is_empty() && o.msgs.is_empty());
        assert!(p.has(8) && !p.has(7) && !p.has(0) && p.get_mut(9).is_some() && p.get_mut(10).is_none());
        p.show(8);
        assert_eq!(p.shown(), vec![8]);
        p.show(42); // inconnue : rien ne bouge
        assert_eq!(p.active, 8);
    }

    #[test]
    fn two_at_once() {
        let mut next = 0;
        let mut p = panel(&["claude"], &mut next); // 1
        p.toggle_split(); // une seule conversation : reste éteint
        assert_eq!((p.split, p.second, p.shown()), (false, 0, vec![1]));
        p.add("chatgpt", &mut next); // 2
        p.add("gemini", &mut next); // 3
        p.show(1);
        p.toggle_split();
        assert_eq!((p.split, p.shown()), (true, vec![1, 3])); // en bas : la plus récente après celle du haut
        p.show(3); // celle du bas : les deux s'échangent
        assert_eq!(p.shown(), vec![3, 1]);
        p.show(2); // une autre : elle prend le haut, le bas reste
        assert_eq!(p.shown(), vec![2, 1]);
        p.add("grok", &mut next); // 4, montrée en haut
        assert_eq!(p.shown(), vec![4, 1]);
        p.toggle_split();
        assert_eq!((p.split, p.second, p.shown()), (false, 0, vec![4]));
    }

    /// Raccourcis et Ctrl+F d'une conversation ne valent que si elle est à l'écran, comme sa vue (`show`) : volet affiché,
    /// conversation montrée, emplacement reçu de la page du volet. Une conversation cachée qui les envoie, c'est sa page qui
    /// les simule (Ctrl+T ou Ctrl+Tab agiraient sans qu'on la voie), sauf celle qui vient de recevoir le clavier
    /// (`Cmd::New`, `Cmd::Show`) : jusqu'à son emplacement, une image plus tard, un raccourci ou un Ctrl+F qu'on y tape
    /// est écarté.
    #[test]
    fn only_a_conversation_on_screen_has_the_keyboard() {
        let mut next = 0;
        let mut p = panel(&["claude", "chatgpt", "gemini"], &mut next); // 1, 2, 3 ; 3 montrée
        let at = |id| Slot { id, l: 0.0, t: 44.0, r: 0.0, b: 0.0 };
        assert!(!p.on_screen(3, true)); // montrée, emplacement pas encore reçu : vue cachée
        p.slots = vec![at(3)];
        assert!(p.on_screen(3, true));
        assert!(!p.on_screen(3, false)); // volet fermé, plein écran ou fenêtre réduite
        assert!(!p.on_screen(1, true) && !p.on_screen(2, true) && !p.on_screen(42, true)); // pas montrées, inconnue
        p.show(1); // emplacement de 3 encore là (la page du volet n'a pas répondu) : ni 3, qui n'est plus montrée, ni 1
        assert!(!p.on_screen(3, true) && !p.on_screen(1, true));
        p.toggle_split(); // « deux à la fois » : 1 en haut, 3 en bas
        p.slots = vec![at(1), at(3)];
        assert!(p.on_screen(1, true) && p.on_screen(3, true) && !p.on_screen(2, true));
        p.slots = vec![]; // choix d'un fournisseur (« + ») : vues cachées
        assert!(!p.on_screen(1, true) && !p.on_screen(3, true));
    }

    #[test]
    fn closing() {
        let mut next = 0;
        let mut p = panel(&["claude", "chatgpt", "gemini"], &mut next); // 1, 2, 3
        p.show(1);
        p.toggle_split(); // [1, 3]
        assert!(p.close(42).is_none());
        // celle du haut fermée : celle du bas monte, la plus récente des autres descend
        assert_eq!(p.close(1).map(|c| c.id), Some(1));
        assert_eq!((p.split, p.shown()), (true, vec![3, 2]));
        // celle du bas fermée : une seule reste, « deux à la fois » s'éteint
        assert_eq!(p.close(2).map(|c| c.provider.clone()), Some("chatgpt".to_string()));
        assert_eq!((p.split, p.second, p.shown()), (false, 0, vec![3]));
        // sans « deux à la fois » : la montrée fermée laisse la place à la dernière restante
        p.add("grok", &mut next); // 4
        p.add("lechat", &mut next); // 5
        p.show(4);
        p.close(4);
        assert_eq!(p.shown(), vec![5]);
        // une cachée fermée : la montrée ne bouge pas
        p.close(3);
        assert_eq!(p.shown(), vec![5]);
        p.close(5);
        assert!(p.convs.is_empty() && p.active == 0 && p.second == 0 && p.shown().is_empty());
    }

    #[test]
    fn closing_stops_the_answer() {
        let mut next = 0;
        let mut p = panel(&[OLLAMA, "claude"], &mut next); // 1, 2
        let stop = Arc::new(AtomicBool::new(false));
        p.get_mut(1).unwrap().stop = Some(stop.clone());
        assert!(p.get(1).unwrap().busy() && !p.get(2).unwrap().busy());
        assert_eq!(p.close(1).map(|c| c.id), Some(1));
        assert!(stop.load(Ordering::Relaxed)); // le fil de la réponse voit l'arrêt et rend la main
    }

    #[test]
    fn requested_width() {
        let mut p = Panel::default();
        assert_eq!(p.wanted(2000.0), 420.0);
        p.wide = true;
        assert_eq!(p.wanted(2000.0), 1200.0); // 60 % de la fenêtre
        assert_eq!(p.wanted(600.0), 420.0); // jamais moins que la largeur choisie
        p.width = 700;
        assert_eq!(p.wanted(1000.0), 700.0);
    }

    #[test]
    fn displayed_width() {
        assert_eq!(effective(0.0, 1600.0), 0.0); // fermé
        assert_eq!(effective(420.0, 1600.0), 420.0);
        assert_eq!(effective(100.0, 1600.0), MIN_W); // borne basse
        assert_eq!(effective(1500.0, 1600.0), 1600.0 - PAGE_MIN); // la page garde PAGE_MIN
        assert_eq!(effective(420.0, 500.0), MIN_W); // fenêtre étroite : le volet garde MIN_W, la page prend le reste
        assert_eq!(effective(420.0, 100.0), MIN_W); // plus étroite que MIN_W : pas de panique (`clamp` en ferait une)
    }

    #[test]
    fn rectangles() {
        // fenêtre de 1600 × 900, bordure 4, barres de 114 px (favoris compris), volet de 420
        let r = rect(1600.0, 900.0, 4.0, 114.0, 420.0);
        assert_eq!(r, (1176.0, 114.0, 420.0, 782.0));
        assert_eq!(rect(1600.0, 900.0, 0.0, 84.0, 420.0), (1180.0, 84.0, 420.0, 816.0)); // agrandie : sans bordure
        assert_eq!(rect(800.0, 50.0, 4.0, 84.0, 320.0).3, 0.0); // fenêtre plus basse que les barres
        // deux à la fois : en-tête de 44 px, séparateur de 6 px
        let top = Slot { id: 3, l: 0.0, t: 44.0, r: 0.0, b: 372.0 };
        let bottom = Slot { id: 5, l: 0.0, t: 416.0, r: 0.0, b: 0.0 };
        assert_eq!(slot_rect(r, &top), (1176.0, 158.0, 420.0, 366.0));
        assert_eq!(slot_rect(r, &bottom), (1176.0, 530.0, 420.0, 366.0));
        // bord glissé : les retraits restent justes à la nouvelle largeur
        assert_eq!(slot_rect(rect(1600.0, 900.0, 4.0, 114.0, 600.0), &top), (996.0, 158.0, 600.0, 366.0));
        // retraits plus grands que le volet : vue de taille nulle, jamais négative
        assert_eq!(slot_rect(r, &Slot { id: 3, l: 300.0, t: 500.0, r: 300.0, b: 500.0 }), (1476.0, 614.0, 0.0, 0.0));
    }

    #[test]
    fn region_over_the_page() {
        // interface refermée : aucune région, volet ouvert ou non
        assert_eq!(cut(0, 0.0, false, true), None);
        assert_eq!(cut(0, 420.0, false, false), None);
        assert_eq!(cut(0, 420.0, true, true), None);
        // volet fermé : réglages ou tiroir ouverts (avec ou sans menu) et liste de suggestions sans rectangle, aucune
        // région ; un menu seul, la bande et son rectangle
        assert_eq!(cut(300, 0.0, true, false), None);
        assert_eq!(cut(300, 0.0, true, true), None);
        assert_eq!(cut(300, 0.0, false, false), None);
        assert_eq!(cut(300, 0.0, false, true), Some(false));
        // volet ouvert : un menu seul, la bande et son rectangle ; sinon aussi tout ce qui est à gauche du volet
        assert_eq!(cut(300, 420.0, false, true), Some(false));
        assert_eq!(cut(300, 420.0, false, false), Some(true)); // liste de suggestions
        assert_eq!(cut(300, 420.0, true, false), Some(true)); // réglages ou tiroir
        assert_eq!(cut(300, 420.0, true, true), Some(true)); // réglages ou tiroir, avec un menu
    }

    #[test]
    fn slots_from_the_page() {
        let s = parse_slots(&json!([{"id": 3, "l": 0, "t": 44, "r": 0, "b": 372.5}, {"id": 5, "l": 0, "t": 416, "r": 0, "b": 0}]));
        assert_eq!(s, vec![Slot { id: 3, l: 0.0, t: 44.0, r: 0.0, b: 372.5 }, Slot { id: 5, l: 0.0, t: 416.0, r: 0.0, b: 0.0 }]);
        // aucun négatif ne passe (un arrondi de la page à −0,4 px compris) : ramené à 0, la vue reste dans le volet
        assert_eq!(parse_slots(&json!([{"id": 3, "l": -0.4, "t": -50, "r": 20000, "b": 0}])), vec![Slot { id: 3, l: 0.0, t: 0.0, r: 10_000.0, b: 0.0 }]);
        // entrée mal formée écartée, l'autre gardée : NaN (null en JSON), identifiant nul, négatif, fractionnaire,
        // en texte ou trop grand pour un u32, nombre manquant ou en texte, entrée qui n'est pas un objet
        let five = json!({"id": 5, "l": 0, "t": 0, "r": 0, "b": 0});
        for bad in [
            json!({"id": 3, "l": f64::NAN, "t": 0, "r": 0, "b": 0}),
            json!({"id": 0, "l": 0, "t": 0, "r": 0, "b": 0}),
            json!({"id": -3, "l": 0, "t": 0, "r": 0, "b": 0}),
            json!({"id": 1.5, "l": 0, "t": 0, "r": 0, "b": 0}),
            json!({"id": "3", "l": 0, "t": 0, "r": 0, "b": 0}),
            json!({"id": 4_294_967_296u64, "l": 0, "t": 0, "r": 0, "b": 0}),
            json!({"id": 3, "l": 0, "t": 0, "r": 0}),
            json!({"id": 3, "l": "0", "t": 0, "r": 0, "b": 0}),
            json!(7),
        ] {
            assert_eq!(parse_slots(&json!([bad, five])).iter().map(|s| s.id).collect::<Vec<_>>(), [5], "{bad}");
        }
        // plus de deux, ou pas une liste : rien
        assert!(parse_slots(&json!([five, five, five])).is_empty());
        assert!(parse_slots(&five).is_empty() && parse_slots(&json!(null)).is_empty() && parse_slots(&json!([])).is_empty());
    }

    #[test]
    fn messages_from_the_page() {
        let p = |v: Value| parse(&v);
        assert_eq!(p(json!({"cmd": "ready"})), Some(Cmd::Ready));
        assert_eq!(p(json!({"cmd": "new", "p": "claude"})), Some(Cmd::New("claude".into())));
        assert_eq!(p(json!({"cmd": "show", "id": 3})), Some(Cmd::Show(3)));
        assert_eq!(p(json!({"cmd": "close", "id": 4_294_967_295u64})), Some(Cmd::Close(u32::MAX)));
        assert_eq!(p(json!({"cmd": "split"})), Some(Cmd::Split));
        assert_eq!(p(json!({"cmd": "wide"})), Some(Cmd::Wide));
        assert_eq!(p(json!({"cmd": "hide"})), Some(Cmd::Hide));
        assert_eq!(p(json!({"cmd": "width", "w": 512.5, "end": true})), Some(Cmd::Width(512.5, true)));
        // largeur bornée à [0, 10 000] : un glissé au-delà d'un bord ne donne ni négatif ni démesure
        assert_eq!(p(json!({"cmd": "width", "w": -40, "end": false})), Some(Cmd::Width(0.0, false)));
        assert_eq!(p(json!({"cmd": "width", "w": 1e9, "end": false})), Some(Cmd::Width(10_000.0, false)));
        assert_eq!(p(json!({"cmd": "slots", "s": [{"id": 3, "l": 0, "t": 44, "r": 0, "b": 0}]})), Some(Cmd::Slots(vec![Slot { id: 3, l: 0.0, t: 44.0, r: 0.0, b: 0.0 }])));
        assert_eq!(p(json!({"cmd": "slots", "s": []})), Some(Cmd::Slots(vec![]))); // aucune vue de site montrée
        assert_eq!(p(json!({"cmd": "slots"})), Some(Cmd::Slots(vec![]))); // sans liste lisible : aucune non plus
        assert_eq!(p(json!({"cmd": "models"})), Some(Cmd::Models));
        assert_eq!(
            p(json!({"cmd": "send", "id": 5, "text": "Bonjour", "m": "qwen3.5:4b", "think": false})),
            Some(Cmd::Send { id: 5, text: "Bonjour".into(), model: "qwen3.5:4b".into(), think: Some(false) })
        );
        // modèle qui ne réfléchit pas : `think` absent
        assert_eq!(p(json!({"cmd": "send", "id": 5, "text": "Bonjour", "m": "llama"})), Some(Cmd::Send { id: 5, text: "Bonjour".into(), model: "llama".into(), think: None }));
        assert_eq!(p(json!({"cmd": "stop", "id": 5})), Some(Cmd::Stop(5)));
        assert_eq!(p(json!({"cmd": "tab", "id": 3})), Some(Cmd::Tab(3)));
        assert_eq!(p(json!({"cmd": "get_ollama"})), Some(Cmd::GetOllama));
    }

    #[test]
    fn malformed_messages_are_refused() {
        for bad in [
            // identifiants : entiers > 0 qui tiennent dans un u32
            json!({"cmd": "show"}),
            json!({"cmd": "show", "id": 0}),
            json!({"cmd": "close", "id": -3}),
            json!({"cmd": "stop", "id": 1.5}),
            json!({"cmd": "tab", "id": "3"}),
            json!({"cmd": "show", "id": 4_294_967_296u64}),
            json!({"cmd": "send", "id": 0, "text": "a", "m": "m"}),
            // textes bornés : clé de fournisseur 32 caractères, modèle 200, question ASK_MAX
            json!({"cmd": "new", "p": "x".repeat(33)}),
            json!({"cmd": "new", "p": 3}),
            json!({"cmd": "new"}),
            json!({"cmd": "send", "id": 5, "text": "a".repeat(ASK_MAX + 1), "m": "m"}),
            json!({"cmd": "send", "id": 5, "text": "a", "m": "m".repeat(201)}),
            json!({"cmd": "send", "id": 5, "m": "m"}),
            json!({"cmd": "send", "id": 5, "text": "a"}),
            json!({"cmd": "send", "id": 5, "text": "a", "m": "m", "think": "oui"}),
            // largeur : un nombre, et la fin du glissé dite
            json!({"cmd": "width", "w": "420", "end": true}),
            json!({"cmd": "width", "end": true}),
            json!({"cmd": "width", "w": 420}),
            // inconnus
            json!({"cmd": "agent"}),
            json!({"cmd": "NEW", "p": "claude"}),
            json!({"cmd": 3}),
            json!({}),
            json!("ct"),
            json!(null),
            json!([{"cmd": "ready"}]),
        ] {
            assert_eq!(parse(&bad), None, "{bad}");
        }
        // aux bornes exactes : accepté ; une lettre accentuée compte pour un caractère
        assert!(parse(&json!({"cmd": "new", "p": "x".repeat(32)})).is_some());
        assert!(parse(&json!({"cmd": "send", "id": 5, "text": "é".repeat(ASK_MAX), "m": "m".repeat(200)})).is_some());
    }

    #[test]
    fn state_for_the_page() {
        let mut next = 2;
        let mut p = panel(&["claude", OLLAMA, OLLAMA], &mut next); // 3, 4, 5
        p.get_mut(4).unwrap().msgs = vec![msg("user", "caché")];
        let o = p.get_mut(5).unwrap();
        o.msgs = vec![msg("user", "Bonjour"), msg("assistant", "Salut !")];
        o.stop = Some(Arc::new(AtomicBool::new(false)));
        p.open = true;
        p.show(3);
        p.toggle_split(); // [3, 5]
        let mut s = p.state();
        let providers = s.as_object_mut().unwrap().remove("providers").unwrap();
        assert_eq!(
            s,
            json!({"open": true, "active": 3, "second": 5, "split": true, "wide": false,
                "convs": [
                    {"id": 3, "p": "claude", "title": "Claude", "url": "https://claude.ai/new", "busy": false, "model": "", "refused": false, "said": false},
                    // 4, cachée : son échange n'est pas envoyé, mais la page sait qu'il y en a un (garde-fou de sa croix)
                    {"id": 4, "p": "ollama", "title": "Ollama", "url": "", "busy": false, "model": "", "refused": false, "said": true},
                    {"id": 5, "p": "ollama", "title": "Ollama", "url": "", "busy": true, "model": "", "refused": false, "said": true}],
                // échanges des seules conversations Ollama montrées : pas celui de 4, cachée
                "msgs": {"5": [{"role": "user", "content": "Bonjour"}, {"role": "assistant", "content": "Salut !"}]}})
        );
        assert_eq!(providers.as_array().map(Vec::len), Some(PROVIDERS.len()));
        assert_eq!(providers[0], json!({"key": "claude", "name": "Claude", "url": "https://claude.ai/new", "group": 0}));
        assert_eq!(providers[8], json!({"key": "ollama", "name": "Ollama", "url": "", "group": 1}));
        // volet vide
        assert_eq!(Panel::default().state()["convs"], json!([]));
        assert_eq!(Panel::default().state()["msgs"], json!({}));
    }

    #[test]
    fn saved_and_restored() {
        let mut next = 10;
        let mut p = panel(&["claude", OLLAMA, "chatgpt"], &mut next); // 11, 12, 13
        p.get_mut(11).unwrap().url = "https://claude.ai/chat/abc".into();
        let o = p.get_mut(12).unwrap();
        o.title = "Recette de crêpes".into();
        o.model = "qwen3.5:4b".into();
        o.msgs = vec![msg("user", "Une recette ?"), msg("assistant", "Volontiers.")];
        p.show(12);
        p.toggle_split(); // [12, 13]
        p.open = true;
        p.width = 515;
        p.wide = true;
        let s = p.to_saved();
        assert_eq!((s.open, s.width, s.wide, s.split, s.active, s.second), (true, 515, true, true, 1, 2)); // rangs dans `convs`
        assert_eq!(s.convs[0], SavedConv { provider: "claude".into(), title: "Claude".into(), url: "https://claude.ai/chat/abc".into(), model: String::new(), msgs: vec![] });
        assert_eq!((s.convs[1].model.as_str(), s.convs[1].msgs.len()), ("qwen3.5:4b", 2));
        // relu : identifiants neufs pris au compteur, même volet, aucune vue
        let mut next = 40;
        let q = Panel::from_saved(s.clone(), &mut next);
        assert_eq!(next, 43);
        assert_eq!(q.convs.iter().map(|c| c.id).collect::<Vec<_>>(), [41, 42, 43]);
        assert_eq!((q.active, q.second, q.split, q.open, q.width, q.wide), (42, 43, true, true, 515, true));
        assert!(q.view.is_none() && q.convs.iter().all(|c| c.wv.is_none() && !c.busy()));
        assert_eq!(q.to_saved(), s);
    }

    /// Volt fermé pendant une réponse d'Ollama : pas encore commencée, elle n'est pas enregistrée (la question suivante
    /// renverrait ce tour vide à Ollama) ; commencée, elle reste, comme après « Arrêter ».
    #[test]
    fn an_answer_not_yet_begun_is_not_saved() {
        let mut next = 0;
        let mut p = panel(&[OLLAMA], &mut next); // 1
        p.get_mut(1).unwrap().msgs = vec![msg("user", "Q"), msg("assistant", "")];
        assert_eq!(p.to_saved().convs[0].msgs, vec![msg("user", "Q")]);
        p.get_mut(1).unwrap().msgs[1].content = "Bonj".into();
        assert_eq!(p.to_saved().convs[0].msgs, vec![msg("user", "Q"), msg("assistant", "Bonj")]);
    }

    #[test]
    fn old_or_partial_saved_state() {
        // fournisseur retiré du catalogue écarté, rangs suivis ; champs absents : valeurs par défaut
        let s: Saved = serde_json::from_str(r#"{"split":true,"active":2,"second":0,"convs":[{"provider":"bard","url":"https://bard.google.com/"},{"provider":"claude"},{"provider":"ollama","msgs":[{"role":"user","content":"Salut"}]}]}"#).unwrap();
        assert_eq!((s.open, s.width, s.wide), (false, WIDTH, false));
        let mut next = 0;
        let p = Panel::from_saved(s, &mut next);
        assert_eq!(next, 2);
        assert_eq!(p.convs.iter().map(|c| c.provider.as_str()).collect::<Vec<_>>(), ["claude", OLLAMA]);
        // `active` (rang 2) suit Ollama ; `second` (rang 0) visait l'écartée : la plus récente autre la remplace
        assert_eq!((p.active, p.second, p.split), (2, 1, true));
        let c = p.get(1).unwrap();
        assert_eq!((c.title.as_str(), c.url.as_str()), ("Claude", "https://claude.ai/new")); // repris du catalogue
        assert_eq!(p.get(2).unwrap().msgs, vec![msg("user", "Salut")]);
        // largeur nulle : jamais un volet ouvert mais invisible ; une adresse qui n'est pas https ne rouvre que le site
        let s: Saved = serde_json::from_str(r#"{"open":true,"width":0,"convs":[{"provider":"claude","title":"x","url":"file:///C:/Windows/win.ini"},{"provider":"gemini","url":"javascript:alert(1)"}]}"#).unwrap();
        let p = Panel::from_saved(s, &mut next);
        assert_eq!((p.open, p.width, p.active, p.split), (true, MIN_W as u32, 3, false)); // `active` absent : rang 0
        assert_eq!(p.convs.iter().map(|c| (c.title.as_str(), c.url.as_str())).collect::<Vec<_>>(), [("x", "https://claude.ai/new"), ("Gemini", "https://gemini.google.com/app")]);
        // rien d'enregistré
        let p = Panel::from_saved(Saved::default(), &mut next);
        assert!(p.convs.is_empty() && p.active == 0 && p.shown().is_empty() && !p.open && p.width == WIDTH);
    }

    /// La page du volet est de confiance : rien n'y entre en HTML (textes de Volt, d'un modèle ou d'un site), sa CSP ne
    /// laisse tourner que ses scripts à elle (nonce), et sa zone de saisie s'arrête à la borne de `parse` : au-delà, la
    /// question serait refusée sans réponse, et « Arrêter » resterait affiché.
    #[test]
    fn the_panel_page_is_safe() {
        for bad in ["innerHTML", "outerHTML", "insertAdjacentHTML", "document.write"] {
            assert!(!HTML.contains(bad), "{bad} dans ai.html");
        }
        assert!(HTML.contains(r#"<meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'nonce-volt'; style-src 'unsafe-inline'; img-src https: data:">"#), "CSP à nonce d'ai.html");
        assert!(HTML.contains(&format!("ta.maxLength={ASK_MAX};")), "maxLength de la zone de saisie d'ai.html différent de ASK_MAX");
    }

    #[test]
    fn ai_json_on_disk() {
        let dir = std::env::temp_dir().join(format!("volt-ai-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        assert_eq!(load(&dir), Saved::default()); // absent
        let mut next = 0;
        let mut s = panel(&["claude", OLLAMA], &mut next).to_saved();
        save(&dir, &s);
        assert_eq!(load(&dir), s);
        s.open = true;
        save(&dir, &s); // le renommage remplace l'ancien ai.json
        assert_eq!(load(&dir), s);
        assert!(!dir.join("ai.json.tmp").exists());
        // illisible : état par défaut, et le fichier mis de côté en .bak au lieu d'être écrasé
        fs::write(dir.join("ai.json"), b"{pas du json").unwrap();
        assert_eq!(load(&dir), Saved::default());
        assert!(dir.join("ai.json.bak").exists() && !dir.join("ai.json").exists());
        // ancien fichier, retouché dans le Bloc-notes (BOM)
        fs::write(dir.join("ai.json"), b"\xEF\xBB\xBF{\"open\":true}").unwrap();
        assert_eq!(load(&dir), Saved { open: true, ..Saved::default() });
        fs::remove_dir_all(&dir).unwrap();
    }
}

#[cfg(test)]
mod finitions {
    use super::*;

    fn conv(id: u32, provider: &str, url: &str) -> Conv {
        Conv { id, provider: provider.into(), title: String::new(), url: url.into(), model: String::new(), msgs: vec![], wv: None, stop: None, bg: None }
    }

    #[test]
    fn google_refusal_is_flagged() {
        assert!(refused("https://accounts.google.com/v3/signin/rejected?continue=https%3A%2F%2Fgemini.google.com%2Fapp"));
        assert!(refused("https://accounts.google.com/o/oauth2/auth?error=disallowed_useragent"));
        assert!(!refused("https://accounts.google.com/v3/signin/identifier?flowName=GlifWebSignIn"));
        assert!(!refused("https://claude.ai/new"));
        assert!(!refused("https://chatgpt.com/?q=disallowed_useragent")); // le mot ailleurs que chez Google
        let mut p = Panel::default();
        p.convs.push(conv(7, "gemini", "https://accounts.google.com/v3/signin/rejected"));
        p.convs.push(conv(8, "claude", "https://claude.ai/new"));
        let s = p.state();
        assert_eq!(s["convs"][0]["refused"], json!(true));
        assert_eq!(s["convs"][1]["refused"], json!(false));
    }

    /// Au lancement suivant, seul un site rouvre sa page enregistrée, en https, hors de la page de refus de Google (la
    /// connexion reprend du début) ; une conversation Ollama n'a jamais d'adresse, même dans un ai.json retouché.
    #[test]
    fn only_a_site_comes_back_on_its_page() {
        let saved = |provider: &str, url: &str| SavedConv { provider: provider.into(), url: url.into(), ..Default::default() };
        let s = Saved { convs: vec![saved(OLLAMA, "https://claude.ai/chat/x"), saved("gemini", "https://accounts.google.com/v3/signin/rejected?continue=x"), saved("claude", "https://claude.ai/chat/x")], ..Saved::default() };
        let p = Panel::from_saved(s, &mut 0);
        assert_eq!(p.convs.iter().map(|c| c.url.as_str()).collect::<Vec<_>>(), ["", "https://gemini.google.com/app", "https://claude.ai/chat/x"]);
    }

    #[test]
    fn a_destroyed_conversation_stops_its_answer() {
        let flag = Arc::new(AtomicBool::new(false));
        let mut c = conv(9, OLLAMA, "");
        c.stop = Some(flag.clone());
        let mut p = Panel::default();
        p.convs.push(c);
        drop(p); // fenêtre fermée pendant une réponse
        assert!(flag.load(Ordering::Relaxed));
    }
}
