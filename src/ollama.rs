//! Ollama sur ce PC : le démarrer s'il dort, lister ses modèles, lui poser une question et lire la réponse au fil de
//! l'eau. HTTP/1.0 sur 127.0.0.1:11434, sans dépendance : en 1.0, Ollama ne découpe pas la réponse (« chunked ») et
//! ferme la connexion à la fin, donc une ligne lue = un objet JSON (mesuré sur Ollama 0.30.8, 28/11/2026).

use crate::lang;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

// shortcut: adresse fixe (l'`ollama serve` de Volt y écoute) : un Ollama que l'utilisateur a mis ailleurs (OLLAMA_HOST)
// n'est pas vu et Volt lance le sien ; lire OLLAMA_HOST le jour où ça gêne
pub const ADDR: &str = "127.0.0.1:11434";
/// Silence maximal d'Ollama pendant une réponse (chargement d'un gros modèle compris).
const IDLE: Duration = Duration::from_secs(300);

/// `ollama serve` lancé par Volt, arrêté par `shutdown` ; un Ollama lancé par l'utilisateur n'est jamais touché.
static SERVER: Mutex<Option<Child>> = Mutex::new(None);

/// Morceau de réponse : texte de la réponse et texte de réflexion, l'un ou l'autre souvent vide ; `done` : le dernier.
#[derive(Debug, PartialEq)]
pub struct Piece {
    pub content: String,
    pub thinking: String,
    pub done: bool,
}

/// Modèle installé qui sait tchatter ; `thinking` : il sait « réfléchir » avant de répondre.
#[derive(Debug, PartialEq, Clone, serde::Serialize)]
pub struct Model {
    pub name: String,
    pub size: u64,
    pub thinking: bool,
}

/// Connexion ouverte et requête envoyée. Lectures limitées à 250 ms : un arrêt demandé est vu entre deux. Écritures
/// limitées à 10 s : un Ollama figé qui ne lit plus la requête ne gèle pas le fil de fond.
fn send(addr: &str, method: &str, path: &str, body: &str) -> Result<BufReader<TcpStream>, String> {
    let gone = || lang::t("Ollama ne répond pas");
    let to = addr.to_socket_addrs().ok().and_then(|mut a| a.next()).ok_or_else(gone)?;
    let mut s = TcpStream::connect_timeout(&to, Duration::from_millis(500)).map_err(|_| gone())?;
    let _ = s.set_read_timeout(Some(Duration::from_millis(250)));
    let _ = s.set_write_timeout(Some(Duration::from_secs(10)));
    let req = format!("{method} {path} HTTP/1.0\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len());
    s.write_all(req.as_bytes()).map_err(|_| gone())?;
    Ok(BufReader::new(s))
}

/// Une ligne de la réponse (jusqu'à « \n », ou la fin) ; None : fin de la réponse, ou arrêt demandé.
fn line_of(r: &mut BufReader<TcpStream>, stop: &AtomicBool, idle: Duration) -> Result<Option<String>, String> {
    let (mut buf, t) = (Vec::new(), Instant::now());
    loop {
        if stop.load(Ordering::Relaxed) {
            return Ok(None);
        }
        match r.read_until(b'\n', &mut buf) {
            Ok(0) if buf.is_empty() => return Ok(None),
            Ok(_) => return Ok(Some(String::from_utf8_lossy(&buf).into_owned())),
            // rien depuis 250 ms : les octets déjà lus restent dans `buf` (garanti par read_until)
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) && t.elapsed() < idle => {}
            Err(_) => return Err(lang::t("Ollama ne répond plus")),
        }
    }
}

/// Code de la réponse, en-têtes passés ; None : arrêt demandé.
fn head(r: &mut BufReader<TcpStream>, stop: &AtomicBool, idle: Duration) -> Result<Option<u16>, String> {
    // fermée avant le statut sans arrêt demandé : Ollama s'est arrêté (Quit de l'icône, plantage, mise à jour)
    let Some(status) = line_of(r, stop, idle)? else { return if stop.load(Ordering::Relaxed) { Ok(None) } else { Err(lang::t("Ollama ne répond plus")) } };
    let code = status.split_whitespace().nth(1).and_then(|c| c.parse().ok()).ok_or_else(|| lang::t("réponse d'Ollama illisible"))?;
    while let Some(l) = line_of(r, stop, idle)? {
        if l.trim().is_empty() {
            break;
        }
    }
    Ok(Some(code))
}

/// Reste de la réponse, d'un bloc.
fn rest(r: &mut BufReader<TcpStream>) -> Result<String, String> {
    let (never, mut s) = (AtomicBool::new(false), String::new());
    while let Some(l) = line_of(r, &never, Duration::from_secs(10))? {
        s.push_str(&l);
    }
    Ok(s)
}

/// Raison d'un refus (`{"error": "…"}`).
fn refused(body: &str) -> String {
    match serde_json::from_str::<Value>(body).ok().and_then(|v| v["error"].as_str().map(str::to_string)) {
        Some(e) => lang::te("Ollama : {e}", e),
        None => lang::t("Ollama a refusé la demande"),
    }
}

/// Ollama répond en HTTP (le port s'ouvre 0,4 s après le lancement, la première réponse arrive vers 3 s) ; faux, sans
/// attendre la réponse, si `stop` passe à true.
fn ready(addr: &str, stop: &AtomicBool) -> bool {
    send(addr, "GET", "/api/version", "").and_then(|mut r| head(&mut r, stop, Duration::from_secs(5))).is_ok_and(|c| c == Some(200))
}

/// `ollama.exe` : dossier de l'installeur, sinon un dossier absolu du PATH (une entrée « . » ou relative lancerait un
/// ollama.exe du dossier courant).
fn exe() -> Option<PathBuf> {
    let local = std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join(r"Programs\Ollama\ollama.exe"));
    local.filter(|p| p.is_file()).or_else(|| std::env::split_paths(&std::env::var_os("PATH")?).map(|d| d.join("ollama.exe")).find(|p| p.is_absolute() && p.is_file()))
}

/// Met l'`ollama serve` de Volt dans un objet tâche « tué à la fermeture », jamais refermé ici : Windows le ferme quand
/// Volt s'arrête, même planté, et arrête alors le serveur et les `llama-server` qu'il a lancés pour les modèles, que
/// `kill` laisserait tourner. En cas d'échec, le serveur tourne hors de l'objet, comme sans lui.
fn in_job(child: &Child) {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::JobObjects::{AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, SetInformationJobObject};
    unsafe {
        let Ok(job) = CreateJobObjectW(None, windows::core::PCWSTR::null()) else { return };
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if SetInformationJobObject(job, JobObjectExtendedLimitInformation, &info as *const _ as _, size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32).is_ok() {
            let _ = AssignProcessToJobObject(job, HANDLE(child.as_raw_handle()));
        }
    }
}

/// Ollama prêt à répondre : déjà lancé, ou lancé ici sans fenêtre (`ollama serve`) puis attendu 15 s au plus. `stop`
/// passé à true (« Arrêter », fenêtre fermée) rend la main aussitôt, sans erreur : `chat`, qui le lit aussi, ne demande
/// alors rien.
pub fn ensure(stop: &AtomicBool) -> Result<(), String> {
    // lu avant (aucune connexion pour rien) et après : un arrêt pendant la sonde rend `ready` faux, Ollama serait lancé
    if stop.load(Ordering::Relaxed) || ready(ADDR, stop) || stop.load(Ordering::Relaxed) {
        return Ok(());
    }
    start()?;
    wait(ADDR, stop, || SERVER.lock().unwrap_or_else(|e| e.into_inner()).as_mut().and_then(|c| c.try_wait().ok().flatten()))
}

/// Attend 15 s au plus qu'Ollama réponde ; `stop` passé à true l'arrête, sans erreur. `ended` : fin de l'`ollama serve`
/// de Volt (port déjà pris, plantage), qui arrête l'attente aussitôt. Lue avant `ready` : un autre Ollama qui a pris le
/// port entre-temps répond quand même.
fn wait(addr: &str, stop: &AtomicBool, mut ended: impl FnMut() -> Option<ExitStatus>) -> Result<(), String> {
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(15) {
        let end = ended();
        // lu des deux côtés, comme dans `ensure` : un arrêt pendant la sonde rend Ok, même avec `end`, sans les 150 ms
        if stop.load(Ordering::Relaxed) || ready(addr, stop) || stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        if let Some(s) = end {
            // détail en français : ExitStatus s'affiche en anglais (« exit code: 1 ») ; un plantage (NTSTATUS, bit haut
            // levé) en hexadécimal comme chez lui : 0xc0000005 se cherche mieux que -1073741819
            let why = s.code().map_or_else(|| lang::t("il s'est arrêté"), |c| lang::te("il s'est arrêté (code {e})", if c < 0 { format!("{:#x}", c as u32) } else { c.to_string() }));
            return Err(lang::te("Ollama ne démarre pas : {e}", why));
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    Err(lang::t("Ollama ne répond pas"))
}

/// Erreur d'`ensure` quand Ollama n'est pas installé : main.rs la reconnaît, la page du volet propose de l'installer.
pub fn missing() -> String {
    lang::t("Ollama n'est pas installé sur ce PC")
}

/// Lance `ollama serve`, sauf s'il tourne déjà depuis un lancement de Volt. Le verrou n'est tenu que le temps du
/// lancement : deux conversations à la fois ne lancent qu'un serveur, et `shutdown` (fermeture de Volt) n'attend
/// jamais les 15 s d'`ensure`.
fn start() -> Result<(), String> {
    let mut server = SERVER.lock().unwrap_or_else(|e| e.into_inner());
    // lancé par Volt puis arrêté (plantage) : on le relance
    if server.as_mut().is_some_and(|c| !matches!(c.try_wait(), Ok(None))) {
        *server = None;
    }
    if server.is_none() {
        let exe = exe().ok_or_else(missing)?;
        let child = Command::new(exe)
            .arg("serve")
            .env("OLLAMA_HOST", ADDR) // il écoute là où Volt l'appelle, même si l'utilisateur a réglé OLLAMA_HOST autrement
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
            .spawn()
            .map_err(|e| lang::te("Ollama ne démarre pas : {e}", e))?;
        in_job(&child); // tout de suite : aucun modèle n'est chargé avant la première question
        *server = Some(child);
    }
    Ok(())
}

/// Fermeture de Volt : arrête l'Ollama que Volt a lancé (jamais celui de l'utilisateur).
pub fn shutdown() {
    if let Some(mut c) = SERVER.lock().unwrap_or_else(|e| e.into_inner()).take() {
        let _ = c.kill();
        let _ = c.wait();
    }
}

/// Modèles installés qui savent tchatter.
pub fn models() -> Result<Vec<Model>, String> {
    models_at(ADDR)
}

fn models_at(addr: &str) -> Result<Vec<Model>, String> {
    let never = AtomicBool::new(false);
    let mut r = send(addr, "GET", "/api/tags", "")?;
    let code = head(&mut r, &never, Duration::from_secs(10))?.unwrap_or(0);
    let body = rest(&mut r)?;
    if code != 200 {
        return Err(refused(&body));
    }
    Ok(parse_models(&body))
}

/// Modèles de /api/tags qui savent tchatter : `capabilities` contient « completion » (absent : Ollama ancien, gardé).
/// Les modèles cloud d'Ollama (`remote_model`) sont écartés : ils calculent sur ollama.com, pas sur ce PC.
pub fn parse_models(body: &str) -> Vec<Model> {
    let v: Value = serde_json::from_str(body).unwrap_or_default();
    v["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| {
            // modèle cloud d'Ollama (`ollama ls` le reconnaît ainsi) : il calcule sur ollama.com, pas sur ce PC
            if m["remote_model"].as_str().is_some_and(|r| !r.is_empty()) {
                return None;
            }
            let caps: Vec<&str> = m["capabilities"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
            // shortcut: un vieil Ollama, sans `capabilities`, garde tous ses modèles : un modèle d'embedding peut y être
            // pris par défaut (le plus petit) ; passer par /api/show si un utilisateur a un vieil Ollama
            if !m["capabilities"].is_null() && !caps.contains(&"completion") {
                return None;
            }
            Some(Model { name: m["name"].as_str()?.to_string(), size: m["size"].as_u64().unwrap_or(0), thinking: caps.contains(&"thinking") })
        })
        .collect()
}

/// Pose la conversation `msgs` (rôle, texte) au modèle ; `on` reçoit chaque morceau. Rend la main à la fin de la
/// réponse, ou dès que `stop` passe à true : la connexion fermée, Ollama cesse de calculer (mesuré).
pub fn chat(model: &str, msgs: &[(String, String)], think: Option<bool>, stop: &AtomicBool, on: impl FnMut(Piece)) -> Result<(), String> {
    chat_at(ADDR, model, msgs, think, stop, on)
}

fn chat_at(addr: &str, model: &str, msgs: &[(String, String)], think: Option<bool>, stop: &AtomicBool, mut on: impl FnMut(Piece)) -> Result<(), String> {
    let messages: Vec<Value> = msgs.iter().map(|(role, content)| json!({"role": role, "content": content})).collect();
    // keep_alive court : un joueur qui lance une partie juste après récupère vite la mémoire vidéo du modèle
    let mut body = json!({"model": model, "messages": messages, "stream": true, "keep_alive": "2m"});
    if let Some(t) = think {
        body["think"] = json!(t);
    }
    // arrêté pendant `ensure` (« Arrêter », fenêtre fermée) : rien n'est demandé, Ollama ne charge pas le modèle pour rien
    if stop.load(Ordering::Relaxed) {
        return Ok(());
    }
    let mut r = send(addr, "POST", "/api/chat", &body.to_string())?;
    let Some(code) = head(&mut r, stop, IDLE)? else { return Ok(()) };
    if code != 200 {
        return Err(refused(&rest(&mut r)?));
    }
    while let Some(line) = line_of(&mut r, stop, IDLE)? {
        if line.trim().is_empty() {
            continue;
        }
        let p = parse_line(&line)?;
        let done = p.done;
        on(p);
        if done {
            return Ok(());
        }
    }
    // fin sans la ligne `done`, par laquelle le vrai Ollama finit toujours : arrêt demandé, ou Ollama arrêté en pleine réponse
    if stop.load(Ordering::Relaxed) { Ok(()) } else { Err(lang::t("Ollama ne répond plus")) }
}

/// Morceaux d'une réponse (que `run` passe à la fonction qu'il reçoit) regroupés : `out(réponse, réflexion)` au plus
/// une fois par `every`, jamais vide, puis ce qui reste à la fin.
pub fn grouped(every: Duration, mut out: impl FnMut(String, String), run: impl FnOnce(&mut dyn FnMut(Piece)) -> Result<(), String>) -> Result<(), String> {
    let (mut said, mut thought, mut at) = (String::new(), String::new(), Instant::now());
    let r = run(&mut |p: Piece| {
        said.push_str(&p.content);
        thought.push_str(&p.thinking);
        if at.elapsed() >= every && !(said.is_empty() && thought.is_empty()) {
            out(std::mem::take(&mut said), std::mem::take(&mut thought));
            at = Instant::now();
        }
    });
    if !said.is_empty() || !thought.is_empty() {
        out(said, thought);
    }
    r
}

/// Une ligne du flux de /api/chat.
pub fn parse_line(line: &str) -> Result<Piece, String> {
    let v: Value = serde_json::from_str(line.trim()).map_err(|_| lang::t("réponse d'Ollama illisible"))?;
    if let Some(e) = v["error"].as_str() {
        return Err(lang::te("Ollama : {e}", e));
    }
    let m = &v["message"];
    Ok(Piece { content: m["content"].as_str().unwrap_or_default().to_string(), thinking: m["thinking"].as_str().unwrap_or_default().to_string(), done: v["done"].as_bool().unwrap_or(false) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::net::TcpListener;
    use std::sync::mpsc;

    /// Faux Ollama : à la première connexion, lit la requête (renvoyée par le canal), répond `reply` puis ferme.
    fn fake(reply: &'static str) -> (String, mpsc::Receiver<String>) {
        slow(vec![(reply, 0)], 0)
    }

    /// Faux Ollama lent : envoie chaque morceau après sa pause (ms), puis garde la connexion ouverte `linger` ms.
    fn slow(steps: Vec<(&'static str, u64)>, linger: u64) -> (String, mpsc::Receiver<String>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap().to_string();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let mut req = vec![0u8; 8192];
            let n = s.read(&mut req).unwrap_or(0);
            let _ = tx.send(String::from_utf8_lossy(&req[..n]).into_owned());
            for (chunk, pause) in steps {
                std::thread::sleep(Duration::from_millis(pause));
                let _ = s.write_all(chunk.as_bytes());
            }
            std::thread::sleep(Duration::from_millis(linger));
        });
        (addr, rx)
    }

    #[test]
    fn a_line_of_the_stream() {
        assert_eq!(parse_line(r#"{"message":{"role":"assistant","content":"Bon"},"done":false}"#), Ok(Piece { content: "Bon".into(), thinking: String::new(), done: false }));
        assert_eq!(parse_line(r#"{"message":{"role":"assistant","content":"","thinking":"Hmm"},"done":false}"#).unwrap().thinking, "Hmm");
        assert!(parse_line(r#"{"message":{"role":"assistant","content":""},"done":true,"done_reason":"stop"}"#).unwrap().done);
        assert_eq!(parse_line(r#"{"error":"model 'x' not found"}"#), Err("Ollama : model 'x' not found".to_string()));
        assert!(parse_line("pas du json").is_err());
    }

    #[test]
    fn only_chat_models_are_listed() {
        let body = r#"{"models":[{"name":"qwen3.5:4b","size":3100000000,"capabilities":["completion","vision","tools","thinking"]},{"name":"qwen3-embedding:0.6b","size":600000000,"capabilities":["tools","thinking","embedding"]},{"name":"deepseek-r1:70b","size":42520397873,"capabilities":["tools","thinking","completion"]},{"name":"gpt-oss:120b-cloud","remote_model":"gpt-oss:120b","remote_host":"https://ollama.com:443","size":384,"capabilities":["completion","tools","thinking"]},{"name":"vieux:1b","size":1}]}"#;
        let m = parse_models(body);
        assert_eq!(m.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(), ["qwen3.5:4b", "deepseek-r1:70b", "vieux:1b"]);
        assert!(m[0].thinking && m[0].size == 3_100_000_000 && !m[2].thinking);
        assert!(parse_models("illisible").is_empty());
    }

    #[test]
    fn chat_reads_the_stream_until_done() {
        let (addr, req) = fake("HTTP/1.0 200 OK\r\nContent-Type: application/x-ndjson\r\n\r\n{\"message\":{\"content\":\"\",\"thinking\":\"je pense\"},\"done\":false}\n{\"message\":{\"content\":\"Bon\"},\"done\":false}\n{\"message\":{\"content\":\"jour\"},\"done\":false}\n{\"message\":{\"content\":\"\"},\"done\":true}\n");
        let mut got = vec![];
        let msgs = [("user".to_string(), "Salut".to_string())];
        chat_at(&addr, "qwen3.5:4b", &msgs, Some(false), &AtomicBool::new(false), |p| got.push(p)).unwrap();
        assert_eq!(got.iter().map(|p| p.content.as_str()).collect::<String>(), "Bonjour");
        assert_eq!(got[0].thinking, "je pense");
        assert!(got.last().unwrap().done);
        let r = req.recv().unwrap();
        assert!(r.starts_with("POST /api/chat HTTP/1.0\r\n"), "{r}");
        assert!(r.contains(r#""stream":true"#) && r.contains(r#""think":false"#) && r.contains(r#""keep_alive":"2m""#) && r.contains(r#""content":"Salut""#), "{r}");
    }

    #[test]
    fn a_refusal_gives_ollamas_reason() {
        let (addr, _) = fake("HTTP/1.0 404 Not Found\r\nContent-Type: application/json\r\n\r\n{\"error\":\"model 'nope' not found\"}");
        assert_eq!(chat_at(&addr, "nope", &[], None, &AtomicBool::new(false), |_| {}), Err("Ollama : model 'nope' not found".to_string()));
    }

    #[test]
    fn no_think_field_for_a_model_that_does_not_think() {
        let (addr, req) = fake("HTTP/1.0 200 OK\r\n\r\n{\"message\":{\"content\":\"ok\"},\"done\":true}\n");
        chat_at(&addr, "llama", &[], None, &AtomicBool::new(false), |_| {}).unwrap();
        assert!(!req.recv().unwrap().contains("think"));
    }

    #[test]
    fn a_stop_before_sending_asks_nothing() {
        // « Arrêter » ou fenêtre fermée pendant `ensure` : aucune connexion, Ollama ne charge pas le modèle pour rien ; ni
        // pour savoir s'il répond (`wait`), qui sur un port fermé attendrait 500 ms
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let (addr, stop, mut n) = (l.local_addr().unwrap().to_string(), AtomicBool::new(true), 0);
        assert_eq!(wait(&addr, &stop, || None), Ok(()));
        assert_eq!(chat_at(&addr, "m", &[], None, &stop, |_| n += 1), Ok(()));
        l.set_nonblocking(true).unwrap();
        assert_eq!((n, l.accept().err().map(|e| e.kind())), (0, Some(ErrorKind::WouldBlock)));
    }

    #[test]
    fn stop_while_the_model_loads_is_not_an_error() {
        // question partie, rien avant le statut (gros modèle qui charge) : « Arrêter » rend la main, sans erreur
        let (addr, _) = slow(vec![], 5000);
        let (stop, t, mut n) = (AtomicBool::new(false), Instant::now(), 0);
        let r = std::thread::scope(|s| {
            s.spawn(|| {
                std::thread::sleep(Duration::from_millis(300));
                stop.store(true, Ordering::Relaxed);
            });
            chat_at(&addr, "m", &[], None, &stop, |_| n += 1)
        });
        assert_eq!((r, n), (Ok(()), 0));
        assert!(t.elapsed() < Duration::from_secs(1), "{:?}", t.elapsed()); // pas à la fermeture du faux Ollama, à 5 s
    }

    #[test]
    fn stop_while_ollama_starts_is_not_an_error() {
        use std::os::windows::process::ExitStatusExt;
        // « Arrêter » pendant le démarrage d'Ollama (port ouvert, pas encore de réponse) : la main tout de suite, sans
        // erreur, et non à sa première réponse ou au bout des 15 s ; même si l'`ollama serve` de Volt vient de s'arrêter
        // (port déjà pris par cet Ollama qui démarre)
        for end in [None, Some(ExitStatus::from_raw(1))] {
            let (addr, _) = slow(vec![], 5000);
            let (stop, t) = (AtomicBool::new(false), Instant::now());
            let r = std::thread::scope(|s| {
                s.spawn(|| {
                    std::thread::sleep(Duration::from_millis(300));
                    stop.store(true, Ordering::Relaxed);
                });
                wait(&addr, &stop, || end)
            });
            assert_eq!(r, Ok(()), "{end:?}");
            assert!(t.elapsed() < Duration::from_secs(1), "{:?}", t.elapsed());
        }
    }

    #[test]
    fn answer_pieces_are_grouped() {
        let piece = |c: &str, t: &str| Piece { content: c.into(), thinking: t.into(), done: false };
        let pair = |c: &str, t: &str| (c.to_string(), t.to_string());
        // rapprochés : partis ensemble, à la fin ; l'erreur de la réponse est rendue
        let mut got = vec![];
        let r = grouped(Duration::from_secs(60), |c, t| got.push((c, t)), |on| {
            on(piece("Bon", "hmm"));
            on(piece("jour", ""));
            Err("x".into())
        });
        assert_eq!((r, got), (Err("x".to_string()), vec![pair("Bonjour", "hmm")]));
        // délai écoulé à chaque morceau : chacun part seul, jamais un envoi vide (la ligne `done` est souvent vide)
        let mut got = vec![];
        grouped(Duration::ZERO, |c, t| got.push((c, t)), |on| {
            on(piece("a", ""));
            on(piece("", ""));
            on(piece("", "b"));
            Ok(())
        })
        .unwrap();
        assert_eq!(got, [pair("a", ""), pair("", "b")]);
        // un envoi relance le délai : les morceaux qui suivent partent ensemble, à la fin
        let mut got = vec![];
        grouped(Duration::from_millis(300), |c, t| got.push((c, t)), |on| {
            on(piece("a", ""));
            std::thread::sleep(Duration::from_millis(400));
            on(piece("b", ""));
            on(piece("c", ""));
            on(piece("d", ""));
            Ok(())
        })
        .unwrap();
        assert_eq!(got, [pair("ab", ""), pair("cd", "")]);
    }

    #[test]
    fn a_server_that_stops_is_not_waited_for() {
        use std::os::windows::process::ExitStatusExt;
        // l'`ollama serve` de Volt s'est arrêté (port déjà pris, plantage) : l'erreur tout de suite, pas au bout de 15 s
        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port(); // port libéré aussitôt
        let (t, never) = (Instant::now(), AtomicBool::new(false));
        assert_eq!(wait(&format!("127.0.0.1:{port}"), &never, || Some(ExitStatus::from_raw(1))), Err("Ollama ne démarre pas : il s'est arrêté (code 1)".to_string()));
        assert!(t.elapsed() < Duration::from_secs(3), "{:?}", t.elapsed());
        // plantage (NTSTATUS, bit haut levé) : le code en hexadécimal, comme Windows le donne
        assert_eq!(wait(&format!("127.0.0.1:{port}"), &never, || Some(ExitStatus::from_raw(0xC000_0005))), Err("Ollama ne démarre pas : il s'est arrêté (code 0xc0000005)".to_string()));
        // un autre Ollama a pris le port entre-temps : il répond, Volt s'en sert
        assert_eq!(wait(&fake("HTTP/1.0 200 OK\r\n\r\n{\"version\":\"0.30.8\"}").0, &never, || Some(ExitStatus::from_raw(1))), Ok(()));
    }

    #[test]
    fn an_answer_cut_short_is_an_error() {
        // Ollama arrêté pendant la réponse (avant `done`) ou avant le statut : jamais pris pour une réponse finie
        let gone = "Ollama ne répond plus".to_string();
        let (addr, _) = fake("HTTP/1.0 200 OK\r\n\r\n{\"message\":{\"content\":\"a\"},\"done\":false}\n");
        assert_eq!(chat_at(&addr, "m", &[], None, &AtomicBool::new(false), |_| {}), Err(gone.clone()));
        assert_eq!(chat_at(&fake("").0, "m", &[], None, &AtomicBool::new(false), |_| {}), Err(gone.clone()));
        assert_eq!(models_at(&fake("").0), Err(gone));
    }

    #[test]
    fn stop_during_a_silence_is_seen_at_once() {
        // une ligne puis 5 s de silence (gros modèle qui charge) : « Arrêter » à 300 ms rend la main au délai de lecture suivant
        let (addr, _) = slow(vec![("HTTP/1.0 200 OK\r\n\r\n{\"message\":{\"content\":\"a\"},\"done\":false}\n", 0)], 5000);
        let (stop, t, mut n) = (AtomicBool::new(false), Instant::now(), 0);
        let r = std::thread::scope(|s| {
            s.spawn(|| {
                std::thread::sleep(Duration::from_millis(300));
                stop.store(true, Ordering::Relaxed);
            });
            chat_at(&addr, "m", &[], None, &stop, |_| n += 1)
        });
        assert_eq!((r, n), (Ok(()), 1));
        assert!(t.elapsed() < Duration::from_secs(1), "{:?}", t.elapsed());
    }

    #[test]
    fn a_line_cut_by_a_pause_stays_whole() {
        // la ligne arrive en deux fois, à 400 ms d'écart : le délai de lecture expire au milieu sans rien perdre
        let (addr, _) = slow(vec![("HTTP/1.0 200 OK\r\n\r\n{\"message\":{\"con", 0), ("tent\":\"Bonjour\"},\"done\":true}\n", 400)], 0);
        let mut got = vec![];
        chat_at(&addr, "m", &[], None, &AtomicBool::new(false), |p| got.push(p)).unwrap();
        assert_eq!(got, [Piece { content: "Bonjour".into(), thinking: String::new(), done: true }]);
    }

    #[test]
    fn a_silent_ollama_is_an_error_not_a_hang() {
        // connexion acceptée puis plus rien : passé le silence permis, une erreur (sinon la conversation resterait occupée)
        let (addr, _) = slow(vec![], 5000);
        let mut r = send(&addr, "GET", "/api/tags", "").unwrap();
        let t = Instant::now();
        assert_eq!(line_of(&mut r, &AtomicBool::new(false), Duration::from_millis(300)), Err("Ollama ne répond plus".to_string()));
        assert!(t.elapsed() < Duration::from_secs(1), "{:?}", t.elapsed());
    }

    #[test]
    fn models_from_a_fake_server() {
        let (addr, req) = fake("HTTP/1.0 200 OK\r\nContent-Type: application/json\r\n\r\n{\"models\":[{\"name\":\"qwen3.5:4b\",\"size\":5,\"capabilities\":[\"completion\"]}]}");
        assert_eq!(models_at(&addr).unwrap(), vec![Model { name: "qwen3.5:4b".into(), size: 5, thinking: false }]);
        assert!(req.recv().unwrap().starts_with("GET /api/tags HTTP/1.0\r\n"));
    }

    #[test]
    fn nothing_listening_is_an_error_not_a_hang() {
        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port(); // port libéré aussitôt
        let addr = format!("127.0.0.1:{port}");
        let t = Instant::now();
        assert!(!ready(&addr, &AtomicBool::new(false)));
        assert!(models_at(&addr).is_err());
        assert!(t.elapsed() < Duration::from_secs(3));
    }

    /// Contre le vrai Ollama du PC (charge le plus petit modèle sur la carte graphique) :
    /// `cargo test --release ollama -- --ignored`, jamais pendant une partie de l'utilisateur.
    #[test]
    #[ignore]
    fn real_ollama() {
        ensure(&AtomicBool::new(false)).unwrap();
        let m = models().unwrap();
        let small = m.iter().min_by_key(|m| m.size).expect("aucun modèle de tchat");
        let mut text = String::new();
        let msgs = [("user".to_string(), "Réponds juste : OK".to_string())];
        chat(&small.name, &msgs, small.thinking.then_some(false), &AtomicBool::new(false), |p| text.push_str(&p.content)).unwrap();
        assert!(!text.trim().is_empty());
        shutdown();
    }
}
