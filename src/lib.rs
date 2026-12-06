use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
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
    banned_words: Vec<String>,
}

#[derive(Deserialize)]
struct GenReq {
    code: String,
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
    }
    for (i, s) in p.shots.iter().enumerate() {
        if s.visual.trim().is_empty() || s.lighting.trim().is_empty() {
            e.push(format!("shot {} needs both a visual and a lighting note", i + 1));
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
    let v: Value = res.json().await?;
    if status >= 400 {
        let msg = v["error"]["message"].as_str().unwrap_or("Gemini returned an error");
        return Err(Error::RustError(msg.to_string()));
    }
    v["candidates"][0]["content"]["parts"][0]["text"]
        .as_str()
        .map(|s| s.to_string())
        .ok_or_else(|| Error::RustError("Gemini returned no text".into()))
}

fn build_prompt(r: &GenReq, direction: &str, spec: &str, fixes: &[String]) -> String {
    let c = &r.client;
    let mut p = format!(
        "CLIENT\nBrand: {}\nIndustry: {}\nAudience: {}\nOffer: {}\nBrand tone: {}\nBrand guidelines: {}\nNever use these words: {}\n\nDIRECTION (internal, never mention it): {}\n\nFORMAT: {}\nLANGUAGE: {}\nEXTRA NOTES: {}\n",
        c.brand, c.industry, c.audience, c.offer, c.tone, c.guidelines,
        c.banned_words.join(", "), direction, spec, r.language, r.extra
    );
    if !fixes.is_empty() {
        p.push_str("\nYour previous attempt failed these automatic checks. Fix every one:\n");
        for f in fixes {
            p.push_str(&format!("- {f}\n"));
        }
    }
    p
}

// ---------- routes ----------

fn err(msg: &str, code: u16) -> Result<Response> {
    Ok(Response::from_json(&json!({ "error": msg }))?.with_status(code))
}

async fn generate(body: Value, env: &Env, code_ok: &dyn Fn(&str) -> bool) -> Result<Response> {
    let req: GenReq = match serde_json::from_value(body) {
        Ok(r) => r,
        Err(e) => return err(&format!("bad request: {e}"), 400),
    };
    if !code_ok(&req.code) {
        return err("invalid access key", 401);
    }
    let Some(direction) = goal_direction(&req.goal) else { return err("unknown goal", 400) };
    let Some((target, spec)) = format_spec(&req.format) else { return err("unknown format", 400) };
    let model = clean_model(&req.model);
    let key = env.secret("GEMINI_KEY")?.to_string();

    let mut fixes: Vec<String> = Vec::new();
    for attempt in 1..=MAX_TRIES {
        let prompt = build_prompt(&req, direction, spec, &fixes);
        let text = gemini(&key, &model, &prompt).await?;
        match serde_json::from_str::<Plan>(text.trim()) {
            Ok(plan) => {
                let problems = validate(&plan, target, &req.client.banned_words, &req.language);
                if problems.is_empty() {
                    return Response::from_json(&json!({
                        "plan": plan,
                        "checks": {"passed": true, "attempts": attempt}
                    }));
                }
                fixes = problems;
            }
            Err(e) => fixes = vec![format!("output was not valid JSON in the required shape: {e}")],
        }
    }
    // Nothing unverified is ever returned.
    Ok(Response::from_json(&json!({
        "error": "could not produce a script that passed every check",
        "problems": fixes
    }))?
    .with_status(422))
}

async fn route(mut req: Request, env: &Env) -> Result<Response> {
    if req.method() != Method::Post {
        return err("not found", 404);
    }
    let path = req.path();
    let codes = env.secret("CODES")?.to_string();
    let code_ok = |c: &str| codes.split(',').any(|x| !x.trim().is_empty() && x.trim() == c.trim());
    let body: Value = req.json().await?;
    match path.as_str() {
        "/verify" => Response::from_json(&json!({"ok": code_ok(body["code"].as_str().unwrap_or(""))})),
        "/generate" => generate(body, env, &code_ok).await,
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
