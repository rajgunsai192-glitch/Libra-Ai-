use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use hmac::{Hmac, Mac};
use sha2::Sha256;
use worker::*;

const MAX_TRIES: usize = 3;
const DEFAULT_MODEL: &str = "gemini-3.8-flash";
// Strategy words must never reach the client-facing script.
const JARGON: [&str; 5] = ["fomo", "scarcity", "agitation", "bernays", "persuasion technique"];

const SYSTEM: &str = r#"You are a Senior Ad Scriptwriter and Production Planner with 10+ years in Indian and global agencies.
Write natural, conversational copy a real person would say aloud. No generic AI phrases. Never invent claims, prices, statistics or testimonials the client did not give. Never name real celebrities; describe cast as role and look only. Never mention any marketing theory or technique by name.
Return ONLY one JSON object, no markdown, in exactly this shape:
{"hook": string,
 "shots": [{"seconds": integer, "visual": string, "dialogue": string, "on_screen_text": string, "lighting": string}],
 "cast": [{"role": string, "look": string}],
 "costume": string,
 "cta": string,
 "caption": string}
Rules: shots are in order and the first shot is the hook. "lighting" says where light comes from and its mood. "costume" describes character costume and getup. The caption ends with a call to action and has 5 to 8 hashtags. For timed formats the shot seconds must add up exactly to the target. For static posters use one shot per layout block with seconds 0."#;

// ---------- request / response types ----------

#[derive(Deserialize, Default)]
struct Client {
    brand: String,
    #[serde(default)]
    industry: String,
    #[serde(default)]
    audience: String,
    #[serde(default)]
    offer: String,
    #[serde(default)]
    tone: String,
    #[serde(default)]
    guidelines: String,
    #[serde(default)]
    order_method: String,
    #[serde(default)]
    banned_words: Vec<String>,
}

#[derive(Deserialize)]
struct GenReq {
    client: Client,
    goal: String,
    format: String,
    language: String,
    #[serde(default)]
    extra: String,
    #[serde(default)]
    model: String,
}

#[derive(Deserialize, Serialize)]
struct Shot {
    seconds: u32,
    visual: String,
    dialogue: String,
    on_screen_text: String,
    lighting: String,
}

#[derive(Deserialize, Serialize)]
struct Cast {
    role: String,
    look: String,
}

#[derive(Deserialize, Serialize)]
struct Plan {
    hook: String,
    shots: Vec<Shot>,
    cast: Vec<Cast>,
    costume: String,
    cta: String,
    caption: String,
}

// ---------- hidden strategy lives here, not in the browser ----------

fn goal_direction(goal: &str) -> Option<&'static str> {
    Some(match goal {
        "Attract Premium/Status Buyers" => "Frame the product as a marker of who the buyer is and the circle they belong to. Sell the identity and how others will see them. Exclusive, never loud or discount-led.",
        "Create Urgent Action (Limited Offer)" => "Make waiting feel costly using only the real deadline or limited availability in the client's offer. Show others already acting. Give a fast, friction-free next step. Never invent scarcity.",
        "Build Deep Emotional Trust" => "Tell one small, specific human moment the audience recognises. Let the feeling land first; the brand appears as the dependable presence in it. Soft, sincere CTA.",
        "Solve Customer Pain Point" => "Open on the problem exactly as the customer would say it to a friend, sharpen the cost of leaving it, then present the offer as the clear, easy relief.",
        _ => return None,
    })
}

// Returns (target seconds if timed, description)
fn format_spec(format: &str) -> Option<(Option<u32>, &'static str)> {
    Some(match format {
        "20-Sec High-Retention Reel" => (Some(20), "20-second vertical Reel, about 45-55 spoken words. Pattern interrupt in the first frame, a new visual beat every 2-3 seconds, payoff and CTA in the last 4 seconds."),
        "30-Sec Meta/TVC Video Ad" => (Some(30), "30-second Meta or TV ad: hook, build, payoff, with spoken and on-screen CTA."),
        "Static Poster Copy" => (None, "Static poster: headline, sub-line, supporting line, CTA. Describe the layout in visuals."),
        "Corporate Film Concept" => (None, "60-90 second corporate film concept, scene by scene, with tone and music direction. Seconds are indicative."),
        _ => return None,
    })
}

// ---------- pure Rust checks: AI is never trusted on these ----------

fn full_text(p: &Plan) -> String {
    let mut t = format!("{} {} {} {}", p.hook, p.cta, p.caption, p.costume);
    for s in &p.shots {
        t.push_str(&format!(" {} {} {}", s.visual, s.dialogue, s.on_screen_text));
    }
    for c in &p.cast {
        t.push_str(&format!(" {} {}", c.role, c.look));
    }
    t
}

fn validate(p: &Plan, target: Option<u32>, banned: &[String], lang: &str) -> Vec<String> {
    let mut e: Vec<String> = Vec::new();
    if p.hook.trim().is_empty() {
        e.push("hook is empty".into());
    }
    if p.shots.is_empty() {
        e.push("there are no shots".into());
    }
    if let Some(t) = target {
        let sum: u32 = p.shots.iter().map(|s| s.seconds).sum();
        if sum != t {
            e.push(format!("shot seconds add up to {sum}, they must add up to exactly {t}"));
        }
        if let Some(f) = p.shots.first() {
            if f.seconds > 3 {
                e.push(format!("first shot is {}s, the hook shot must be 3s or less", f.seconds));
            }
        }
        if p.shots.iter().any(|s| s.seconds == 0) {
            e.push("every shot needs at least 1 second".into());
        }
        for (i, s) in p.shots.iter().enumerate() {
            let words = s.dialogue.split_whitespace().count() as u32;
            let max = s.seconds * 3 + 1;
            if words > max {
                e.push(format!("shot {} has {words} spoken words in {}s, too fast to say aloud; use at most {max}", i + 1, s.seconds));
            }
        }
    }
    for (i, s) in p.shots.iter().enumerate() {
        if s.visual.trim().is_empty() || s.lighting.trim().is_empty() {
            e.push(format!("shot {} needs both a visual and a lighting note", i + 1));
        }
        if s.dialogue.contains("...") || s.dialogue.contains('\u{2026}') {
            e.push(format!("shot {} dialogue is unfinished (contains ...)", i + 1));
        }
    }
    if p.cast.is_empty() {
        e.push("cast is empty".into());
    }
    if p.costume.trim().is_empty() {
        e.push("costume and getup is empty".into());
    }
    if p.cta.trim().is_empty() {
        e.push("call to action is empty".into());
    }
    let tags = p.caption.split_whitespace().filter(|w| w.starts_with('#') && w.len() > 1).count();
    if !(5..=8).contains(&tags) {
        e.push(format!("caption has {tags} hashtags, it needs 5 to 8"));
    }

    let all = full_text(p).to_lowercase();
    let words = banned
        .iter()
        .map(|w| w.trim().to_lowercase())
        .filter(|w| !w.is_empty())
        .chain(JARGON.iter().map(|s| s.to_string()));
    for w in words {
        if all.contains(&w) {
            e.push(format!("contains forbidden word or phrase '{w}'"));
        }
    }

    if lang == "Gujarati" {
        let spoken: String = format!("{} {} {}", p.hook, p.cta, p.shots.iter().map(|s| s.dialogue.as_str()).collect::<Vec<_>>().join(" "));
        let letters = spoken.chars().filter(|c| c.is_alphabetic()).count();
        let guj = spoken.chars().filter(|c| ('\u{0A80}'..='\u{0AFF}').contains(c)).count();
        if letters > 0 && guj * 100 / letters < 40 {
            e.push("the spoken lines must be written in Gujarati script".into());
        }
    }
    if lang == "Roman Gujarati" {
        let spoken = format!("{} {} {}", p.hook, p.cta, p.shots.iter().map(|s| s.dialogue.as_str()).collect::<Vec<_>>().join(" "));
        if spoken.chars().any(|c| ('\u{0A80}'..='\u{0AFF}').contains(&c)) {
            e.push("the spoken lines must be in English letters, not Gujarati script".into());
        }
    }
    e
}

// ---------- Gemini ----------

fn clean_model(m: &str) -> String {
    let ok = !m.is_empty() && m.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.');
    if ok { m.to_string() } else { DEFAULT_MODEL.to_string() }
}

async fn gemini(key: &str, model: &str, prompt: &str) -> Result<String> {
    let url = format!("https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent");
    let body = json!({
        "systemInstruction": {"parts": [{"text": SYSTEM}]},
        "contents": [{"role": "user", "parts": [{"text": prompt}]}],
        "generationConfig": {"temperature": 0.9, "responseMimeType": "application/json"}
    });
    let mut h = Headers::new();
    h.set("Content-Type", "application/json")?;
    h.set("x-goog-api-key", key)?;
    let mut init = RequestInit::new();
    init.with_method(Method::Post).with_headers(h).with_body(Some(body.to_string().into()));
    let req = Request::new_with_init(&url, &init)?;
    let mut res = Fetch::Request(req).send().await?;
    let status = res.status_code();
    let raw = res.text().await?;
    let v: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
    if status >= 400 {
        let msg = v["error"]["message"].as_str().unwrap_or("Gemini returned an error");
        let busy = matches!(status, 404 | 429 | 500 | 502 | 503 | 504);
        return Err(Error::RustError(if busy { format!("BUSY:{msg}") } else { msg.to_string() }));
    }
    v["candidates"][0]["content"]["parts"][0]["text"]
        .as_str()
        .map(|s| s.to_string())
        .ok_or_else(|| Error::RustError("Gemini returned no text".into()))
}

fn lang_note(lang: &str) -> &'static str {
    match lang {
        "Gujarati" => "Gujarati, written in Gujarati script for all spoken lines and text",
        "Roman Gujarati" => "Gujarati written in English letters (Roman script) the way people type it on WhatsApp. Do not use Gujarati script",
        "Hinglish" => "Hinglish (Hindi and English mixed), written in Roman letters",
        _ => "English",
    }
}

// Tries the chosen model first, then backups, when Google reports it busy, limited or missing.
async fn gemini_with_fallback(key: &str, model: &str, prompt: &str) -> Result<String> {
    let mut models: Vec<String> = vec![model.to_string()];
    for m in ["gemini-3.5-flash-lite", "gemini-3.5-flash"] {
        if !models.iter().any(|x| x == m) {
            models.push(m.to_string());
        }
    }
    let mut last: Option<Error> = None;
    for m in &models {
        match gemini(key, m, prompt).await {
            Ok(t) => return Ok(t),
            Err(e) => {
                if e.to_string().starts_with("BUSY:") {
                    last = Some(e);
                    continue;
                }
                return Err(e);
            }
        }
    }
    Err(last.unwrap_or_else(|| Error::RustError("BUSY:no model available".into())))
}

fn build_prompt(r: &GenReq, direction: &str, spec: &str, fixes: &[String]) -> String {
    let c = &r.client;
    let mut p = format!(
        "CLIENT\nBrand: {}\nIndustry: {}\nAudience: {}\nOffer: {}\nBrand tone: {}\nBrand guidelines: {}\nNever use these words: {}\nHow customers order (use ONLY this for the call to action; if empty, do not invent phone numbers, links or apps): {}\n\nDIRECTION (internal, never mention it): {}\n\nFORMAT: {}\nLANGUAGE: {}\nEXTRA NOTES: {}\n",
        c.brand, c.industry, c.audience, c.offer, c.tone, c.guidelines,
        c.banned_words.join(", "), c.order_method, direction, spec, lang_note(&r.language), r.extra
    );
    if !fixes.is_empty() {
        p.push_str("\nYour previous attempt failed these automatic checks. Fix every one:\n");
        for f in fixes {
            p.push_str(&format!("- {f}\n"));
        }
    }
    p
}

// ---------- auth: signed session tokens ----------

type HmacSha256 = Hmac<Sha256>;
const TOKEN_HOURS: u64 = 12;

struct Auth {
    agency: i32,
    admin: bool,
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

fn mac(secret: &str, msg: &str) -> HmacSha256 {
    let mut m = HmacSha256::new_from_slice(secret.as_bytes()).expect("hmac accepts any key length");
    m.update(msg.as_bytes());
    m
}

fn key_hash(secret: &str, code: &str) -> String {
    hex(&mac(secret, &format!("key:{}", code.trim())).finalize().into_bytes())
}

fn now_ms() -> u64 {
    Date::now().as_millis()
}

fn make_token(secret: &str, agency: i32, admin: bool) -> String {
    let exp = now_ms() + TOKEN_HOURS * 3_600_000;
    let body = format!("{agency}.{}.{exp}", if admin { "a" } else { "u" });
    let sig = hex(&mac(secret, &format!("tok:{body}")).finalize().into_bytes());
    format!("{body}.{sig}")
}

fn read_token(secret: &str, token: &str) -> Option<Auth> {
    let p: Vec<&str> = token.split('.').collect();
    if p.len() != 4 {
        return None;
    }
    let body = format!("{}.{}.{}", p[0], p[1], p[2]);
    mac(secret, &format!("tok:{body}")).verify_slice(&unhex(p[3])?).ok()?;
    let exp: u64 = p[2].parse().ok()?;
    if exp < now_ms() {
        return None;
    }
    Some(Auth { agency: p[0].parse().ok()?, admin: p[1] == "a" })
}

// ---------- database rows ----------

#[derive(Deserialize)]
struct ActiveRow { active: i32 }
#[derive(Deserialize)]
struct NameRow { id: i32, name: String }
#[derive(Deserialize)]
struct IdRow { id: i32 }
#[derive(Deserialize)]
struct PlanRow { plan: String }
#[derive(Deserialize, Serialize)]
struct ClientRow { id: i32, data: String }
#[derive(Deserialize, Serialize)]
struct ScriptRow { id: i32, brand: String, format: String, language: String, created_at: f64 }
#[derive(Deserialize, Serialize)]
struct AgencyRow { id: i32, name: String, active: i32, scripts: i32 }

// ---------- routes ----------

fn err(msg: &str, code: u16) -> Result<Response> {
    Ok(Response::from_json(&json!({ "error": msg }))?.with_status(code))
}

async fn auth(body: &Value, secret: &str, db: &D1Database) -> Result<Option<Auth>> {
    let Some(a) = read_token(secret, body["token"].as_str().unwrap_or("")) else { return Ok(None) };
    if a.admin {
        return Ok(Some(a));
    }
    let row = db
        .prepare("SELECT active FROM agencies WHERE id = ?1")
        .bind(&[a.agency.into()])?
        .first::<ActiveRow>(None)
        .await?;
    Ok(match row {
        Some(r) if r.active == 1 => Some(a),
        _ => None,
    })
}

async fn login(body: &Value, env: &Env, db: &D1Database, secret: &str) -> Result<Response> {
    let code = body["code"].as_str().unwrap_or("").trim().to_string();
    if code.is_empty() {
        return err("invalid key", 401);
    }
    if let Ok(admin) = env.secret("ADMIN_KEY") {
        if admin.to_string() == code {
            return Response::from_json(&json!({"token": make_token(secret, 0, true), "role": "admin", "name": "Admin"}));
        }
    }
    let row = db
        .prepare("SELECT id, name FROM agencies WHERE key_hash = ?1 AND active = 1")
        .bind(&[key_hash(secret, &code).as_str().into()])?
        .first::<NameRow>(None)
        .await?;
    match row {
        Some(r) => Response::from_json(&json!({"token": make_token(secret, r.id, false), "role": "agency", "name": r.name})),
        None => err("invalid key", 401),
    }
}

async fn generate(body: Value, env: &Env, db: &D1Database, agency: i32) -> Result<Response> {
    let req: GenReq = match serde_json::from_value(body) {
        Ok(r) => r,
        Err(e) => return err(&format!("bad request: {e}"), 400),
    };
    let Some(direction) = goal_direction(&req.goal) else { return err("unknown goal", 400) };
    let Some((target, spec)) = format_spec(&req.format) else { return err("unknown format", 400) };
    let model = clean_model(&req.model);
    let key = env.secret("GEMINI_KEY")?.to_string();

    let mut fixes: Vec<String> = Vec::new();
    for attempt in 1..=MAX_TRIES {
        let prompt = build_prompt(&req, direction, spec, &fixes);
        let text = match gemini_with_fallback(&key, &model, &prompt).await {
            Ok(t) => t,
            Err(e) => {
                if e.to_string().starts_with("BUSY:") {
                    return err("The AI service is busy right now. Please try again in a minute.", 503);
                }
                return Err(Error::RustError(format!("gemini call: {e}")));
            }
        };
        match serde_json::from_str::<Plan>(text.trim()) {
            Ok(plan) => {
                let problems = validate(&plan, target, &req.client.banned_words, &req.language);
                if problems.is_empty() {
                    let plan_json = serde_json::to_string(&plan).unwrap_or_default();
                    let saved = db
                        .prepare("INSERT INTO scripts (agency_id, brand, format, language, plan, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)")
                        .bind(&[
                            agency.into(),
                            req.client.brand.as_str().into(),
                            req.format.as_str().into(),
                            req.language.as_str().into(),
                            plan_json.as_str().into(),
                            (now_ms() as f64).into(),
                        ]);
                    if let Ok(stmt) = saved {
                        let _ = stmt.run().await;
                    }
                    return Response::from_json(&json!({"plan": plan, "checks": {"passed": true, "attempts": attempt}})).map_err(|e| Error::RustError(format!("building reply: {e}")));
                }
                fixes = problems;
            }
            Err(e) => fixes = vec![format!("output was not valid JSON in the required shape: {e}")],
        }
    }
    // Nothing unverified is ever returned.
    Ok(Response::from_json(&json!({"error": "could not produce a script that passed every check", "problems": fixes}))?.with_status(422))
}

async fn route(mut req: Request, env: &Env) -> Result<Response> {
    if req.method() != Method::Post {
        return err("not found", 404);
    }
    let path = req.path();
    let body: Value = req.json().await.map_err(|e| Error::RustError(format!("reading request body: {e}")))?;
    let db = env.d1("DB")?;
    let secret = env.secret("SESSION_SECRET")?.to_string();

    if path == "/login" {
        return login(&body, env, &db, &secret).await;
    }
    let Some(a) = auth(&body, &secret, &db).await? else { return err("please sign in again", 401) };
    let now = now_ms() as f64;

    match path.as_str() {
        "/generate" => generate(body, env, &db, a.agency).await.map_err(|e| Error::RustError(format!("generate step: {e}"))),
        "/clients/list" => {
            let rows = db
                .prepare("SELECT id, data FROM clients WHERE agency_id = ?1 ORDER BY updated_at DESC")
                .bind(&[a.agency.into()])?
                .all()
                .await?
                .results::<ClientRow>()?;
            Response::from_json(&json!({"clients": rows}))
        }
        "/clients/save" => {
            let data = body["client"].to_string();
            if data.len() > 20000 {
                return err("client data is too large", 400);
            }
            if let Some(id) = body["id"].as_i64() {
                db.prepare("UPDATE clients SET data = ?1, updated_at = ?2 WHERE id = ?3 AND agency_id = ?4")
                    .bind(&[data.as_str().into(), now.into(), (id as i32).into(), a.agency.into()])?
                    .run()
                    .await?;
                Response::from_json(&json!({"id": id}))
            } else {
                let row = db
                    .prepare("INSERT INTO clients (agency_id, data, updated_at) VALUES (?1, ?2, ?3) RETURNING id")
                    .bind(&[a.agency.into(), data.as_str().into(), now.into()])?
                    .first::<IdRow>(None)
                    .await?;
                Response::from_json(&json!({"id": row.map(|r| r.id)}))
            }
        }
        "/clients/delete" => {
            let id = body["id"].as_i64().unwrap_or(-1) as i32;
            db.prepare("DELETE FROM clients WHERE id = ?1 AND agency_id = ?2")
                .bind(&[id.into(), a.agency.into()])?
                .run()
                .await?;
            Response::from_json(&json!({"ok": true}))
        }
        "/scripts/list" => {
            let rows = db
                .prepare("SELECT id, brand, format, language, created_at FROM scripts WHERE agency_id = ?1 ORDER BY id DESC LIMIT 30")
                .bind(&[a.agency.into()])?
                .all()
                .await?
                .results::<ScriptRow>()?;
            Response::from_json(&json!({"scripts": rows}))
        }
        "/scripts/get" => {
            let id = body["id"].as_i64().unwrap_or(-1) as i32;
            let row = db
                .prepare("SELECT plan FROM scripts WHERE id = ?1 AND agency_id = ?2")
                .bind(&[id.into(), a.agency.into()])?
                .first::<PlanRow>(None)
                .await?;
            match row {
                Some(r) => Response::from_json(&json!({"plan": serde_json::from_str::<Value>(&r.plan).unwrap_or(Value::Null)})),
                None => err("not found", 404),
            }
        }
        "/admin/list" if a.admin => {
            let rows = db
                .prepare("SELECT id, name, active, (SELECT COUNT(*) FROM scripts WHERE agency_id = agencies.id) AS scripts FROM agencies ORDER BY id DESC")
                .all()
                .await?
                .results::<AgencyRow>()?;
            Response::from_json(&json!({"agencies": rows}))
        }
        "/admin/create" if a.admin => {
            let name = body["name"].as_str().unwrap_or("").trim().to_string();
            let code = body["code"].as_str().unwrap_or("").trim().to_string();
            if name.is_empty() || code.len() < 10 {
                return err("give a name and a key of at least 10 characters", 400);
            }
            let res = db
                .prepare("INSERT INTO agencies (name, key_hash, active, created_at) VALUES (?1, ?2, 1, ?3)")
                .bind(&[name.as_str().into(), key_hash(&secret, &code).as_str().into(), now.into()])?
                .run()
                .await;
            match res {
                Ok(_) => Response::from_json(&json!({"ok": true})),
                Err(_) => err("that key is already in use", 409),
            }
        }
        "/admin/toggle" if a.admin => {
            let id = body["id"].as_i64().unwrap_or(-1) as i32;
            let on: i32 = if body["active"].as_bool().unwrap_or(false) { 1 } else { 0 };
            db.prepare("UPDATE agencies SET active = ?1 WHERE id = ?2").bind(&[on.into(), id.into()])?.run().await?;
            Response::from_json(&json!({"ok": true}))
        }
        _ => err("not found", 404),
    }
}

#[event(fetch)]
async fn main(req: Request, env: Env, _ctx: Context) -> Result<Response> {
    let origin = env.secret("ALLOWED_ORIGIN").map(|s| s.to_string()).unwrap_or_else(|_| "*".into());
    let mut resp = if req.method() == Method::Options {
        Response::empty()?
    } else {
        match route(req, &env).await {
            Ok(r) => r,
            Err(e) => err(&e.to_string(), 500)?,
        }
    };
    let h = resp.headers_mut();
    h.set("Access-Control-Allow-Origin", &origin)?;
    h.set("Access-Control-Allow-Methods", "POST, OPTIONS")?;
    h.set("Access-Control-Allow-Headers", "Content-Type")?;
    Ok(resp)
}
