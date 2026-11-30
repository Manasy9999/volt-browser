// Son par onglet (détection « joue de l'audio », sourdine), plein écran, icône du site, fenêtres demandées par les pages
// et fenêtres de connexion du volet IA, via l'API WebView2.
use std::{cell::Cell, time::{Duration, Instant}};
use webview2_com::{
    AcceleratorKeyPressedEventHandler, ContainsFullScreenElementChangedEventHandler, FaviconChangedEventHandler, FindStartCompletedHandler,
    IsDocumentPlayingAudioChangedEventHandler, GetNonDefaultPermissionSettingsCompletedHandler, NewWindowRequestedEventHandler, SetPermissionStateCompletedHandler,
    WebMessageReceivedEventHandler, ZoomFactorChangedEventHandler,
    Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_KEY_EVENT_KIND, COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN, COREWEBVIEW2_KEY_EVENT_KIND_KEY_UP, COREWEBVIEW2_PERMISSION_KIND,
        COREWEBVIEW2_PERMISSION_STATE, COREWEBVIEW2_PERMISSION_STATE_ALLOW, COREWEBVIEW2_PERMISSION_STATE_DEFAULT, COREWEBVIEW2_PHYSICAL_KEY_STATUS,
        ICoreWebView2Profile4,
    },
    Microsoft::Web::WebView2::Win32::{ICoreWebView2_8, ICoreWebView2_13, ICoreWebView2_15, ICoreWebView2_28, ICoreWebView2Environment15},
    take_pwstr,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CONTROL, VK_F11, VK_SHIFT};
use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, MSG, MsgWaitForMultipleObjects, PM_REMOVE, PeekMessageW, QS_ALLINPUT, TranslateMessage};
use windows::core::{BOOL, HSTRING, Interface, PWSTR};
use wry::{WebView, WebViewExtWindows};

fn wv8(wv: &WebView) -> windows::core::Result<ICoreWebView2_8> {
    wv.webview().cast()
}

/// Appelle `f(joue_du_son)` à chaque changement.
pub fn watch(wv: &WebView, f: impl Fn(bool) + 'static) {
    let Ok(w) = wv8(wv) else { return };
    let h = IsDocumentPlayingAudioChangedEventHandler::create(Box::new(move |sender, _| {
        let mut on = BOOL(0);
        if let Some(s) = sender.and_then(|s| s.cast::<ICoreWebView2_8>().ok()) {
            unsafe { s.IsDocumentPlayingAudio(&mut on)? };
        }
        f(on.as_bool());
        Ok(())
    }));
    let mut token = 0i64;
    let _ = unsafe { w.add_IsDocumentPlayingAudioChanged(&h, &mut token) };
}

/// Appelle `f(plein_écran)` quand la page entre ou sort du plein écran (vidéo YouTube, etc.).
pub fn watch_fullscreen(wv: &WebView, f: impl Fn(bool) + 'static) {
    let h = ContainsFullScreenElementChangedEventHandler::create(Box::new(move |sender, _| {
        let mut on = BOOL(0);
        if let Some(s) = sender {
            unsafe { s.ContainsFullScreenElement(&mut on)? };
        }
        f(on.as_bool());
        Ok(())
    }));
    let mut token = 0i64;
    let _ = unsafe { wv.webview().add_ContainsFullScreenElementChanged(&h, &mut token) };
}

/// Ctrl ou Maj enfoncé : Ctrl+F11 et Maj+F11 restent aux pages (nouvelle feuille de Sheets, « Step Out » de VS Code web).
/// État au moment de la touche, partagé avec le fil du moteur (entrées attachées). Pas l'état physique
/// (GetAsyncKeyState) : il voit aussi les touches tenues dans une autre appli, un jeu par exemple, et F11 serait ignoré.
pub fn ctrl_or_shift() -> bool {
    [VK_CONTROL, VK_SHIFT].iter().any(|k| unsafe { GetKeyState(i32::from(k.0)) } < 0)
}

/// F11 seul dans cette vue : `f()`. Pris par le moteur avant la page, il marche quel que soit le cadre qui a le clavier
/// (cadre d'un autre site, page d'erreur, lecteur PDF) et aucun site ne peut le simuler ; la page ne le voit pas. Une
/// touche tenue (répétition) ne rebascule pas.
pub fn watch_f11(wv: &WebView, f: impl Fn() + 'static) {
    let h = AcceleratorKeyPressedEventHandler::create(Box::new(move |_, args| {
        let Some(a) = args else { return Ok(()) };
        if ctrl_or_shift() {
            return Ok(());
        }
        let (mut kind, mut vk, mut st) = (COREWEBVIEW2_KEY_EVENT_KIND::default(), 0u32, COREWEBVIEW2_PHYSICAL_KEY_STATUS::default());
        unsafe {
            a.KeyEventKind(&mut kind)?;
            a.VirtualKey(&mut vk)?;
            a.PhysicalKeyStatus(&mut st)?;
        }
        if vk == u32::from(VK_F11.0) && (kind == COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN || kind == COREWEBVIEW2_KEY_EVENT_KIND_KEY_UP) {
            unsafe { a.SetHandled(true)? };
            if kind == COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN && !st.WasKeyDown.as_bool() {
                f();
            }
        }
        Ok(())
    }));
    let mut token = 0i64;
    let _ = unsafe { wv.controller().add_AcceleratorKeyPressed(&h, &mut token) };
}

/// Appelle `f(adresse)` quand la page annonce son icône (balise <link rel="icon">, ou /favicon.ico trouvé par le moteur).
pub fn watch_icon(wv: &WebView, f: impl Fn(String) + 'static) {
    let Ok(w) = wv.webview().cast::<ICoreWebView2_15>() else { return };
    let h = FaviconChangedEventHandler::create(Box::new(move |sender, _| {
        if let Some(s) = sender.and_then(|s| s.cast::<ICoreWebView2_15>().ok()) {
            let mut p = PWSTR::null();
            unsafe { s.FaviconUri(&mut p)? };
            f(take_pwstr(p));
        }
        Ok(())
    }));
    let mut token = 0i64;
    let _ = unsafe { w.add_FaviconChanged(&h, &mut token) };
}

/// La page demande une nouvelle fenêtre : rien ne s'ouvre tout seul, `f(adresse, voulu)` décide. `voulu` : la demande
/// vient d'un geste de l'utilisateur (clic sur un lien) et non d'un script lancé tout seul (fenêtre surgissante).
pub fn watch_new_window(wv: &WebView, f: impl Fn(String, bool) + 'static) {
    let h = NewWindowRequestedEventHandler::create(Box::new(move |_, args| {
        if let Some(a) = args {
            let (mut uri, mut user) = (PWSTR::null(), BOOL(0));
            unsafe {
                a.Uri(&mut uri)?;
                a.IsUserInitiated(&mut user)?;
                a.SetHandled(true)?;
            }
            f(take_pwstr(uri), user.as_bool());
        }
        Ok(())
    }));
    let mut token = 0i64;
    let _ = unsafe { wv.webview().add_NewWindowRequested(&h, &mut token) };
}

/// Fenêtres de connexion connues (Google, Microsoft, OpenAI, Apple, xAI, X, GitHub) : un hôte, ou un hôte et le début
/// d'un chemin.
const LOGIN: [&str; 8] = ["accounts.google.com", "login.microsoftonline.com", "login.live.com", "auth.openai.com", "appleid.apple.com", "accounts.x.ai", "x.com/i/oauth2", "github.com/login"];

/// `url` (https) mène à une fenêtre de connexion connue.
fn is_login(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else { return false };
    LOGIN.iter().any(|p| rest.strip_prefix(p).is_some_and(|r| r.is_empty() || r.starts_with(['/', '?', '#'])))
}

/// Fenêtre laissée au moteur, qui garde son lien avec la page (`window.opener`), sur un geste de l'utilisateur seulement
/// (sans lui, une page ouvrirait en boucle de vraies fenêtres, un faux écran de connexion par exemple, qu'un onglet
/// bloque) : une connexion connue, une fenêtre que la page dimensionne ou place (`sized`, ce que font les connexions par
/// fenêtre), ou qu'elle ouvre vide pour la diriger ensuite (`about:blank`, comme MSAL).
fn engine_window(url: &str, user: bool, sized: bool) -> bool {
    user && (is_login(url) || sized || url == "about:blank")
}

/// Nouvelle fenêtre demandée par une conversation de site du volet IA. Une connexion ouverte sur un geste (voir
/// `engine_window`) s'ouvre en vraie fenêtre surgissante du moteur : la page garde `window.opener`, la connexion lui
/// revient et la fenêtre se ferme seule. Le reste ne s'ouvre pas tout seul : `f(adresse, voulu)` décide, comme pour
/// `watch_new_window`.
pub fn watch_new_window_login(wv: &WebView, f: impl Fn(String, bool) + 'static) {
    let h = NewWindowRequestedEventHandler::create(Box::new(move |_, args| {
        let Some(a) = args else { return Ok(()) };
        let (mut uri, mut user, mut sized, mut placed) = (PWSTR::null(), BOOL(0), BOOL(0), BOOL(0));
        unsafe {
            a.Uri(&mut uri)?;
            a.IsUserInitiated(&mut user)?;
            if let Ok(w) = a.WindowFeatures() {
                let _ = w.HasSize(&mut sized);
                let _ = w.HasPosition(&mut placed);
            }
        }
        let uri = take_pwstr(uri);
        let engine = engine_window(&uri, user.as_bool(), sized.as_bool() || placed.as_bool());
        // wry, sans gestionnaire à lui, répond « pris en charge » (refusé, wry-0.57.3 src/webview2/mod.rs:887-889) ; ce
        // gestionnaire, ajouté après le sien, est appelé après lui (ordre d'ajout, à vérifier sur le banc) : sa réponse compte
        unsafe { a.SetHandled(!engine)? };
        if !engine {
            f(uri, user.as_bool());
        }
        Ok(())
    }));
    let mut token = 0i64;
    let _ = unsafe { wv.webview().add_NewWindowRequested(&h, &mut token) };
}

/// Appelle `f(facteur)` quand le zoom de la page change (Ctrl + molette, Ctrl + / −) ; 1.0 = 100 %.
pub fn watch_zoom(wv: &WebView, f: impl Fn(f64) + 'static) {
    let h = ZoomFactorChangedEventHandler::create(Box::new(move |sender, _| {
        if let Some(c) = sender {
            let mut z = 1.0f64;
            unsafe { c.ZoomFactor(&mut z)? };
            f(z);
        }
        Ok(())
    }));
    let mut token = 0i64;
    let _ = unsafe { wv.controller().add_ZoomFactorChanged(&h, &mut token) };
}

pub fn set_zoom(wv: &WebView, z: f64) {
    let _ = unsafe { wv.controller().SetZoomFactor(z) };
}

/// Réglages du moteur que wry coupe d'office : adresse du lien survolé affichée en bas de la page.
pub fn engine_defaults(wv: &WebView) {
    if let Ok(st) = unsafe { wv.webview().Settings() } {
        let _ = unsafe { st.SetIsStatusBarEnabled(true) };
    }
}

/// Ctrl+F : barre de recherche du moteur sur cette page (compteur, suivant, précédent). Son propre raccourci n'ouvre
/// rien dans une vue intégrée : on la demande nous-mêmes. Lancée sans texte, elle s'affiche et attend la saisie. Déjà
/// ouverte, elle est fermée d'abord : relancée telle quelle, elle ne reprend pas le clavier (la frappe irait à la page).
pub fn find(wv: &WebView) {
    unsafe {
        let (Ok(w), Ok(env)) = (wv.webview().cast::<ICoreWebView2_28>(), wv.environment().cast::<ICoreWebView2Environment15>()) else { return };
        let (Ok(f), Ok(o)) = (w.Find(), env.CreateFindOptions()) else { return };
        // shortcut: rouverte, la barre est vide (le texte tapé est perdu : le moteur ne le donne pas, Chrome le garde) ; à
        // revoir si WebView2 rend le clavier à sa barre ouverte, ou donne le texte cherché
        let _ = f.Stop();
        let _ = f.Start(&o, &FindStartCompletedHandler::create(Box::new(|_| Ok(()))));
        FIND_AT.set(Some(Instant::now()));
    }
}

// dernier `find`, toutes vues confondues, tant que le moteur attend pour lui la boucle de messages de Volt (effacé par
// loop_ran ou settle)
thread_local!(static FIND_AT: Cell<Option<Instant>> = const { Cell::new(None) });
// Après Find().Start, le moteur ne finit de monter sa barre de recherche que si la boucle de messages de Volt tourne : une
// vue détruite avant fait planter tout le moteur (plus aucune vue en vie), même 200 ms après si la boucle n'a pas tourné, et
// Find().Stop() n'y change rien. Mesuré (WebView2 158) : 5 ms de boucle ne suffisent pas, 10 à 20 ms si. D'où un délai, et
// non la fin du Start : FindStartCompletedHandler n'est jamais appelé pour une barre ouverte sans texte (rien en 2 s). Marge
// large, on ne l'attend que pour une vue détruite juste après un Ctrl+F : FIND_SETTLE après le `find`, et FIND_PUMP au moins
// tant que la boucle n'a pas tourné passé ce délai (évènements gardés par tao pendant un menu ou la naissance d'une fenêtre,
// rejoués d'affilée : « cf », 2 000 « cd » puis « cw » font 500 ms sans boucle et tuaient le moteur).
const FIND_SETTLE: Duration = Duration::from_millis(300);
const FIND_PUMP: Duration = Duration::from_millis(50);

/// Temps de boucle dû au moteur à `now`, après un `find` lancé à `at` et pas encore suivi d'un tour de boucle passé
/// FIND_SETTLE.
fn settle_left(at: Option<Instant>, now: Instant) -> Option<Duration> {
    at.map(|a| (a + FIND_SETTLE).saturating_duration_since(now).max(FIND_PUMP))
}

/// `find` lancé à `at` encore dû au moteur après un tour de boucle à `now` : s'il date de moins de FIND_SETTLE. Un tour
/// n'est qu'une file vidée une fois, pas le temps de boucle que le moteur attend : tao en finit un dès la fin d'évènements
/// rejoués d'affilée (find + 73 ms mesurés, après « cf » et 300 « cd »).
fn due_after_loop(at: Option<Instant>, now: Instant) -> Option<Instant> {
    at.filter(|a| now.saturating_duration_since(*a) < FIND_SETTLE)
}

/// Tour de la boucle de messages de Volt (RedrawEventsCleared : tao ne l'émet qu'une fois sa file de messages vidée).
pub fn loop_ran() {
    FIND_AT.set(due_after_loop(FIND_AT.get(), Instant::now()));
}

/// Avant de détruire une vue (onglet, conversation, fenêtre, sortie de Volt) : après un `find` qui attend encore la boucle de
/// messages, la fait tourner le temps dû (settle_left), comme une boîte de dialogue. Les évènements de Volt arrivés entre-temps
/// attendent la fin du traitement en cours (tao les garde pour après). Seulement pendant un évènement de fenêtre, de Volt ou
/// du tic : dans MainEventsCleared ou LoopDestroyed, tao plante si son réveil (WaitUntil) arrive pendant la boucle. Dans un
/// évènement de fenêtre, la boucle prend le WM_PAINT sur lequel tao finit sa vague : le redemander (request_redraw), sinon
/// tao attend le message suivant (sortie par Alt+F4 : jusqu'à 25 s mesurées).
pub fn settle() {
    let Some(d) = settle_left(FIND_AT.get(), Instant::now()) else { return };
    let (end, mut msg) = (Instant::now() + d, MSG::default());
    while let Some(left) = end.checked_duration_since(Instant::now()).filter(|l| !l.is_zero()) {
        unsafe {
            if PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            } else {
                MsgWaitForMultipleObjects(None, false, left.as_millis() as u32 + 1, QS_ALLINPUT);
            }
        }
    }
    FIND_AT.set(None); // boucle faite : plus rien de dû
}

/// Dossier où le profil de cette vue enregistre les téléchargements.
pub fn set_download_dir(wv: &WebView, dir: &str) {
    if let Ok(p) = unsafe { wv.webview().cast::<ICoreWebView2_13>().and_then(|w| w.Profile()) } {
        let _ = unsafe { p.SetDefaultDownloadFolderPath(&HSTRING::from(dir)) };
    }
}

/// Messages envoyés par la page (`window.ipc.postMessage`) : `f(texte)`. Reçus ici directement du moteur, parce que wry
/// jette en silence ceux d'une page locale (file://) : leur adresse ne passe pas son analyseur d'adresses web. Sans ça,
/// ni les raccourcis de Volt ni la page de signature ne fonctionnent sur un fichier du PC.
pub fn watch_messages(wv: &WebView, f: impl Fn(String) + 'static) {
    let h = WebMessageReceivedEventHandler::create(Box::new(move |_, args| {
        if let Some(a) = args {
            let mut s = PWSTR::null();
            if unsafe { a.TryGetWebMessageAsString(&mut s) }.is_ok() {
                f(take_pwstr(s));
            }
        }
        Ok(())
    }));
    let mut token = 0i64;
    let _ = unsafe { wv.webview().add_WebMessageReceived(&h, &mut token) };
}

fn profile4(wv: &WebView) -> windows::core::Result<ICoreWebView2Profile4> {
    unsafe { wv.webview().cast::<ICoreWebView2_13>()?.Profile()?.cast() }
}

/// Ce que l'utilisateur a autorisé ou refusé aux sites (caméra, micro, position, notifications…), tel que le moteur le
/// garde dans ce profil : `f([{site, kind, allow}])`, `kind` étant le numéro de l'autorisation dans le moteur.
pub fn permissions(wv: &WebView, f: impl Fn(serde_json::Value) + 'static) {
    let Ok(p) = profile4(wv) else { return f(serde_json::json!([])) };
    let h = GetNonDefaultPermissionSettingsCompletedHandler::create(Box::new(move |_, view| {
        let mut out = vec![];
        if let Some(v) = view {
            let mut n = 0u32;
            unsafe { v.Count(&mut n)? };
            for i in 0..n {
                let (mut k, mut st, mut o) = (COREWEBVIEW2_PERMISSION_KIND::default(), COREWEBVIEW2_PERMISSION_STATE::default(), PWSTR::null());
                unsafe {
                    let s = v.GetValueAtIndex(i)?;
                    s.PermissionKind(&mut k)?;
                    s.PermissionState(&mut st)?;
                    s.PermissionOrigin(&mut o)?;
                }
                out.push(serde_json::json!({"site": take_pwstr(o), "kind": k.0, "allow": st == COREWEBVIEW2_PERMISSION_STATE_ALLOW}));
            }
        }
        f(serde_json::json!(out));
        Ok(())
    }));
    let _ = unsafe { p.GetNonDefaultPermissionSettings(&h) };
}

/// Oublie le choix fait pour ce site et cette autorisation : le site devra redemander.
pub fn forget_permission(wv: &WebView, kind: i32, site: &str) {
    if let Ok(p) = profile4(wv) {
        let h = SetPermissionStateCompletedHandler::create(Box::new(|_| Ok(())));
        let _ = unsafe { p.SetPermissionState(COREWEBVIEW2_PERMISSION_KIND(kind), &HSTRING::from(site), COREWEBVIEW2_PERMISSION_STATE_DEFAULT, &h) };
    }
}

pub fn set_muted(wv: &WebView, muted: bool) {
    if let Ok(w) = wv8(wv) {
        let _ = unsafe { w.SetIsMuted(muted) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_windows_stay_with_the_engine() {
        for u in ["https://accounts.google.com/o/oauth2/v2/auth?client_id=1", "https://login.microsoftonline.com/common/oauth2/v2.0/authorize", "https://login.live.com/oauth20_authorize.srf", "https://auth.openai.com/authorize?x=1", "https://appleid.apple.com/auth/authorize", "https://accounts.x.ai/sign-in", "https://x.com/i/oauth2/authorize?x=1", "https://github.com/login/oauth/authorize", "https://github.com/login"] {
            assert!(is_login(u), "{u}");
        }
        // hôte imité, page ordinaire du même site, http, connexion du site lui-même (elle reste dans la vue)
        for u in ["http://accounts.google.com/", "https://accounts.google.com.example.net/", "https://example.net/accounts.google.com/", "https://github.com/loginx", "https://github.com/anthropics", "https://x.com/home", "https://claude.ai/login", "about:blank", ""] {
            assert!(!is_login(u), "{u}");
        }
        // connexion connue, fenêtre dimensionnée ou vide (MSAL) : au moteur sur un geste seulement ; lien ordinaire : jamais
        assert!(engine_window("https://accounts.google.com/x", true, false) && !engine_window("https://accounts.google.com/x", false, false));
        assert!(engine_window("https://connexion.example.net/", true, true) && !engine_window("https://connexion.example.net/", false, true));
        assert!(engine_window("about:blank", true, false) && !engine_window("about:blank", false, false));
        assert!(!engine_window("https://github.com/anthropics", true, false));
    }

    #[test]
    fn view_closed_after_find_waits_for_the_engine() {
        let t = Instant::now();
        assert_eq!(settle_left(None, t), None); // aucune recherche : rien à attendre
        assert_eq!(settle_left(Some(t), t), Some(FIND_SETTLE)); // « cf » puis « cw » d'un coup : tout le délai
        assert_eq!(settle_left(Some(t), t + Duration::from_millis(100)), Some(FIND_SETTLE - Duration::from_millis(100)));
        // boucle pas tournée depuis (« cf », 2 000 « cd » puis « cw » rejoués d'affilée par tao) : FIND_PUMP, même bien après
        assert_eq!(settle_left(Some(t), t + FIND_SETTLE), Some(FIND_PUMP));
        assert_eq!(settle_left(Some(t), t + Duration::from_secs(2)), Some(FIND_PUMP));
        // tour de boucle dans les FIND_SETTLE qui suivent le `find` (juste après, ou à la fin de « cf » et 300 « cd »
        // rejoués d'affilée par tao) : encore dû ; FIND_SETTLE après : plus rien
        assert_eq!(due_after_loop(Some(t), t + Duration::from_millis(10)), Some(t));
        assert_eq!(due_after_loop(Some(t), t + Duration::from_millis(80)), Some(t));
        assert_eq!(due_after_loop(Some(t), t + FIND_SETTLE - Duration::from_millis(1)), Some(t));
        assert_eq!(due_after_loop(Some(t), t + FIND_SETTLE), None);
        assert_eq!(due_after_loop(None, t), None);
    }
}
