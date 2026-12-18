//! Universal Multilingual Language Detection, Normalization & Cross-Language Intent Routing (Pure Rust).

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LanguageInfo {
    pub code: String,
    pub name: String,
    pub script: String,
    pub is_english: bool,
    pub confidence: String,
}

impl Default for LanguageInfo {
    fn default() -> Self {
        Self {
            code: "en".into(),
            name: "English".into(),
            script: "Latin".into(),
            is_english: true,
            confidence: "default".into(),
        }
    }
}

/// Normalizes ASR/ISO/native language labels (e.g., "hindi", "hi-IN", "Malayalam", "es")
/// into canonical `(iso_639_1, display_name, script)`.
pub fn normalize_language_label(raw: &str) -> LanguageInfo {
    let clean = raw.trim().to_lowercase();
    let base = clean.split(['-', '_']).next().unwrap_or("").trim();
    let (code, name, script) = match base {
        "" | "en" | "eng" | "english" => ("en", "English", "Latin"),
        "hi" | "hin" | "hindi" | "hinglish" => ("hi", "Hindi", "Devanagari"),
        "ml" | "mal" | "malayalam" | "manglish" => ("ml", "Malayalam", "Malayalam"),
        "ta" | "tam" | "tamil" => ("ta", "Tamil", "Tamil"),
        "te" | "tel" | "telugu" => ("te", "Telugu", "Telugu"),
        "kn" | "kan" | "kannada" => ("kn", "Kannada", "Kannada"),
        "bn" | "ben" | "bengali" | "bangla" => ("bn", "Bengali", "Bengali"),
        "gu" | "guj" | "gujarati" => ("gu", "Gujarati", "Gujarati"),
        "pa" | "pan" | "punjabi" => ("pa", "Punjabi", "Gurmukhi"),
        "mr" | "mar" | "marathi" => ("mr", "Marathi", "Devanagari"),
        "ur" | "urd" | "urdu" => ("ur", "Urdu", "Arabic"),
        "ar" | "ara" | "arabic" => ("ar", "Arabic", "Arabic"),
        "fa" | "fas" | "per" | "persian" | "farsi" => ("fa", "Persian", "Arabic"),
        "es" | "spa" | "spanish" | "espanol" | "español" => ("es", "Spanish", "Latin"),
        "fr" | "fra" | "fre" | "french" | "francais" | "français" => ("fr", "French", "Latin"),
        "de" | "deu" | "ger" | "german" | "deutsch" => ("de", "German", "Latin"),
        "pt" | "por" | "portuguese" | "portugues" | "português" => ("pt", "Portuguese", "Latin"),
        "it" | "ita" | "italian" | "italiano" => ("it", "Italian", "Latin"),
        "ru" | "rus" | "russian" => ("ru", "Russian", "Cyrillic"),
        "uk" | "ukr" | "ukrainian" => ("uk", "Ukrainian", "Cyrillic"),
        "tr" | "tur" | "turkish" => ("tr", "Turkish", "Latin"),
        "id" | "ind" | "indonesian" => ("id", "Indonesian", "Latin"),
        "ms" | "msa" | "malay" => ("ms", "Malay", "Latin"),
        "vi" | "vie" | "vietnamese" => ("vi", "Vietnamese", "Latin"),
        "zh" | "zho" | "chi" | "chinese" | "mandarin" | "cantonese" => ("zh", "Chinese", "CJK"),
        "ja" | "jpn" | "japanese" => ("ja", "Japanese", "Japanese"),
        "ko" | "kor" | "korean" => ("ko", "Korean", "Hangul"),
        "th" | "tha" | "thai" => ("th", "Thai", "Thai"),
        "el" | "ell" | "gre" | "greek" => ("el", "Greek", "Greek"),
        "he" | "heb" | "hebrew" => ("he", "Hebrew", "Hebrew"),
        "nl" | "nld" | "dut" | "dutch" => ("nl", "Dutch", "Latin"),
        "pl" | "pol" | "polish" => ("pl", "Polish", "Latin"),
        "sv" | "swe" | "swedish" => ("sv", "Swedish", "Latin"),
        "sw" | "swa" | "swahili" => ("sw", "Swahili", "Latin"),
        "tl" | "fil" | "tagalog" | "filipino" => ("tl", "Filipino", "Latin"),
        _ => {
            // Preserve unknown world language cleanly using caller's label
            return LanguageInfo {
                code: if base.len() <= 8 { base.to_string() } else { "auto".into() },
                name: raw.trim().to_string(),
                script: "Unicode".into(),
                is_english: false,
                confidence: "asr_reported".into(),
            };
        }
    };
    LanguageInfo {
        code: code.to_string(),
        name: name.to_string(),
        script: script.to_string(),
        is_english: code == "en",
        confidence: "normalized".into(),
    }
}

/// Detects the primary script/language of any arbitrary text message or voice transcript,
/// optionally honoring a higher-priority ASR language label (`asr_hint`).
pub fn detect_language(text: &str, asr_hint: Option<&str>) -> LanguageInfo {
    let clean = text.trim();
    if let Some(h) = asr_hint.filter(|s| !s.trim().is_empty()) {
        let norm = normalize_language_label(h);
        if norm.code != "auto" {
            return norm;
        }
    }
    if clean.is_empty() {
        return LanguageInfo::default();
    }

    let mut devanagari = 0usize;
    let mut malayalam = 0usize;
    let mut tamil = 0usize;
    let mut telugu = 0usize;
    let mut kannada = 0usize;
    let mut bengali = 0usize;
    let mut gujarati = 0usize;
    let mut gurmukhi = 0usize;
    let mut arabic = 0usize;
    let mut persian_urdu_ext = 0usize;
    let mut cjk = 0usize;
    let mut kana = 0usize;
    let mut hangul = 0usize;
    let mut cyrillic = 0usize;
    let mut ukrainian_ext = 0usize;
    let mut thai = 0usize;
    let mut greek = 0usize;
    let mut hebrew = 0usize;

    for ch in clean.chars() {
        match ch as u32 {
            0x0900..=0x097F => devanagari += 1,
            0x0D00..=0x0D7F => malayalam += 1,
            0x0B80..=0x0BFF => tamil += 1,
            0x0C00..=0x0C7F => telugu += 1,
            0x0C80..=0x0CFF => kannada += 1,
            0x0980..=0x09FF => bengali += 1,
            0x0A80..=0x0AFF => gujarati += 1,
            0x0A00..=0x0A7F => gurmukhi += 1,
            0x0600..=0x06FF | 0x0750..=0x077F => {
                arabic += 1;
                if matches!(ch, 'پ' | 'چ' | 'ژ' | 'گ' | 'ٹ' | 'ڈ' | 'ڑ' | 'ے') {
                    persian_urdu_ext += 1;
                }
            }
            0x3040..=0x30FF => kana += 1,
            0xAC00..=0xD7AF | 0x1100..=0x11FF => hangul += 1,
            0x4E00..=0x9FFF => cjk += 1,
            0x0400..=0x04FF => {
                cyrillic += 1;
                if matches!(ch, 'ї' | 'Ї' | 'є' | 'Є' | 'ґ' | 'Ґ' | 'і' | 'І') {
                    ukrainian_ext += 1;
                }
            }
            0x0E00..=0x0E7F => thai += 1,
            0x0370..=0x03FF => greek += 1,
            0x0590..=0x05FF => hebrew += 1,
            _ => {}
        }
    }

    if kana > 0 {
        return LanguageInfo { code: "ja".into(), name: "Japanese".into(), script: "Japanese".into(), is_english: false, confidence: "script".into() };
    }
    if hangul > 0 {
        return LanguageInfo { code: "ko".into(), name: "Korean".into(), script: "Hangul".into(), is_english: false, confidence: "script".into() };
    }
    if cjk > 0 {
        return LanguageInfo { code: "zh".into(), name: "Chinese".into(), script: "CJK".into(), is_english: false, confidence: "script".into() };
    }
    if malayalam > 0 {
        return LanguageInfo { code: "ml".into(), name: "Malayalam".into(), script: "Malayalam".into(), is_english: false, confidence: "script".into() };
    }
    if tamil > 0 {
        return LanguageInfo { code: "ta".into(), name: "Tamil".into(), script: "Tamil".into(), is_english: false, confidence: "script".into() };
    }
    if telugu > 0 {
        return LanguageInfo { code: "te".into(), name: "Telugu".into(), script: "Telugu".into(), is_english: false, confidence: "script".into() };
    }
    if kannada > 0 {
        return LanguageInfo { code: "kn".into(), name: "Kannada".into(), script: "Kannada".into(), is_english: false, confidence: "script".into() };
    }
    if devanagari > 0 {
        let code = if ["माझं", "आहे", "मला", "तुम्ही"].iter().any(|w| clean.contains(w)) {
            ("mr", "Marathi")
        } else {
            ("hi", "Hindi")
        };
        return LanguageInfo { code: code.0.into(), name: code.1.into(), script: "Devanagari".into(), is_english: false, confidence: "script".into() };
    }
    if bengali > 0 {
        return LanguageInfo { code: "bn".into(), name: "Bengali".into(), script: "Bengali".into(), is_english: false, confidence: "script".into() };
    }
    if gujarati > 0 {
        return LanguageInfo { code: "gu".into(), name: "Gujarati".into(), script: "Gujarati".into(), is_english: false, confidence: "script".into() };
    }
    if gurmukhi > 0 {
        return LanguageInfo { code: "pa".into(), name: "Punjabi".into(), script: "Gurmukhi".into(), is_english: false, confidence: "script".into() };
    }
    if arabic > 0 {
        if persian_urdu_ext > 0 {
            let is_urdu = ["میرا", "کیا", "ہے", "مجھے", "اور", "نہیں"].iter().any(|w| clean.contains(w));
            return if is_urdu {
                LanguageInfo { code: "ur".into(), name: "Urdu".into(), script: "Arabic".into(), is_english: false, confidence: "script".into() }
            } else {
                LanguageInfo { code: "fa".into(), name: "Persian".into(), script: "Arabic".into(), is_english: false, confidence: "script".into() }
            };
        }
        return LanguageInfo { code: "ar".into(), name: "Arabic".into(), script: "Arabic".into(), is_english: false, confidence: "script".into() };
    }
    if cyrillic > 0 {
        let is_uk = ukrainian_ext > 0;
        return LanguageInfo {
            code: if is_uk { "uk".into() } else { "ru".into() },
            name: if is_uk { "Ukrainian".into() } else { "Russian".into() },
            script: "Cyrillic".into(),
            is_english: false,
            confidence: "script".into(),
        };
    }
    if thai > 0 {
        return LanguageInfo { code: "th".into(), name: "Thai".into(), script: "Thai".into(), is_english: false, confidence: "script".into() };
    }
    if greek > 0 {
        return LanguageInfo { code: "el".into(), name: "Greek".into(), script: "Greek".into(), is_english: false, confidence: "script".into() };
    }
    if hebrew > 0 {
        return LanguageInfo { code: "he".into(), name: "Hebrew".into(), script: "Hebrew".into(), is_english: false, confidence: "script".into() };
    }

    // Romanized & accented Latin-script detection
    let low = format!(" {} ", clean.to_lowercase());
    let has_word = |words: &[&str]| -> usize {
        words
            .iter()
            .filter(|w| low.contains(&format!(" {} ", w)) || low.starts_with(&format!("{} ", w)))
            .count()
    };

    if clean.contains('¿')
        || clean.contains('¡')
        || has_word(&["hola", "revisa", "correo", "correos", "gracias", "mañana", "tareas", "recuerda", "recordatorio", "ayuda", "por", "para"]) >= 2
    {
        return LanguageInfo { code: "es".into(), name: "Spanish".into(), script: "Latin".into(), is_english: false, confidence: "lexical".into() };
    }
    if has_word(&["bonjour", "salut", "vérifie", "verifie", "courriel", "merci", "demain", "aujourd'hui", "rappelle", "tâches", "taches", "aide"]) >= 2 {
        return LanguageInfo { code: "fr".into(), name: "French".into(), script: "Latin".into(), is_english: false, confidence: "lexical".into() };
    }
    if clean.contains('ß')
        || has_word(&["hallo", "bitte", "danke", "heute", "morgen", "erinnere", "aufgaben", "mein", "meine", "überprüfe"]) >= 2
    {
        return LanguageInfo { code: "de".into(), name: "German".into(), script: "Latin".into(), is_english: false, confidence: "lexical".into() };
    }
    if has_word(&["olá", "ola", "obrigado", "obrigada", "amanhã", "amanha", "lembrete", "tarefas", "verificar", "meu", "minha"]) >= 2 {
        return LanguageInfo { code: "pt".into(), name: "Portuguese".into(), script: "Latin".into(), is_english: false, confidence: "lexical".into() };
    }
    if has_word(&["ciao", "grazie", "domani", "ricorda", "compiti", "posta", "aiuta"]) >= 2 {
        return LanguageInfo { code: "it".into(), name: "Italian".into(), script: "Latin".into(), is_english: false, confidence: "lexical".into() };
    }
    if has_word(&["mera", "meri", "karo", "batao", "kya", "hai", "nahi", "bhejo", "kal", "aaj", "baje", "yaad", "shukriya", "namaste", "kaise", "dekho"]) >= 2 {
        return LanguageInfo { code: "hi".into(), name: "Hindi (Hinglish)".into(), script: "Latin".into(), is_english: false, confidence: "romanized".into() };
    }
    if has_word(&["ente", "nokku", "parayu", "entha", "nale", "innu", "nanni", "sugham", "ormippikku", "venam", "cheyyu"]) >= 2 {
        return LanguageInfo { code: "ml".into(), name: "Malayalam (Manglish)".into(), script: "Latin".into(), is_english: false, confidence: "romanized".into() };
    }
    if has_word(&["ennoda", "paaru", "sollu", "naalai", "nandri", "vanakkam", "epdi", "irukku", "pannu"]) >= 2 {
        return LanguageInfo { code: "ta".into(), name: "Tamil (Tanglish)".into(), script: "Latin".into(), is_english: false, confidence: "romanized".into() };
    }

    LanguageInfo::default()
}

/// Checks whether the user explicitly asked Meiyon to respond or translate into a specific target language.
pub fn requested_reply_language(query: &str) -> Option<LanguageInfo> {
    let low = query.to_lowercase();
    let triggers = [
        "reply in ", "respond in ", "answer in ", "speak in ", "talk in ", "translate to ", "translate into ", "in ",
    ];
    let known = [
        "english", "hindi", "malayalam", "tamil", "telugu", "kannada", "bengali", "marathi", "gujarati", "punjabi", "urdu",
        "arabic", "persian", "spanish", "french", "german", "portuguese", "italian", "russian", "turkish", "indonesian",
        "vietnamese", "chinese", "mandarin", "japanese", "korean", "thai", "greek", "hebrew", "dutch", "polish", "swahili",
    ];
    for t in triggers {
        if let Some(pos) = low.find(t) {
            let boundary_ok = pos == 0
                || low[..pos]
                    .chars()
                    .last()
                    .map(|c| !c.is_alphanumeric())
                    .unwrap_or(true);
            if !boundary_ok {
                continue;
            }
            let after = low[pos + t.len()..].trim();
            let first_word = after.split(|c: char| !c.is_alphanumeric()).next().unwrap_or("");
            if known.contains(&first_word) {
                return Some(normalize_language_label(first_word));
            }
        }
    }
    None
}

/// Builds the system-prompt directive guaranteeing native comprehension and matching-language responses.
pub fn language_prompt_directive(input_lang: &LanguageInfo, reply_lang_override: Option<&LanguageInfo>, is_voice: bool) -> String {
    let target = reply_lang_override.unwrap_or(input_lang);
    let voice_note = if is_voice {
        "The user's input came from a voice recording transcript — tolerate minor phonetic/ASR spelling quirks or mixed-language words seamlessly. "
    } else {
        ""
    };
    if !target.is_english {
        format!(
            "Multilingual Rule: {}Detected input language: {} ({}). Understand ANY world language, regional dialect, or code-switched mix (Hinglish/Manglish/etc.). Reply warmly and naturally in **{}** using its natural script/style (unless the user asked otherwise). Keep technical names/URLs intact; execute tool arguments accurately.",
            voice_note, input_lang.name, input_lang.code, target.name
        )
    } else {
        format!(
            "Multilingual Rule: {}You natively understand ANY language or script. Always match the user's language and script naturally if they write or speak in a non-English language (or switch language on request).",
            voice_note
        )
    }
}

/// Cross-language agent routing signals for non-English & romanized queries.
pub fn classify_multilingual_agents(query: &str) -> Vec<&'static str> {
    let low = query.to_lowercase();
    let mut out: Vec<&'static str> = Vec::new();
    let mut push_u = |id: &'static str| {
        if !out.contains(&id) {
            out.push(id);
        }
    };

    let has_any = |kws: &[&str]| kws.iter().any(|k| low.contains(k));

    // Comms (Email + LinkedIn)
    if has_any(&[
        "ईमेल", "मेल", "इनबॉक्स", "लिंक्डइन", "संदेश", "जवाब",
        "ഇമെയിൽ", "മെയിൽ", "ഇൻബോക്സ്", "ലിങ്ക്ഡ്ഇൻ", "സന്ദേശം",
        "மின்னஞ்சல்", "மெயில்", "இன்பாக்ஸ்",
        "البريد", "ايميل", "إيميل", "رسالة", "لينكدإن",
        "correo", "correos", "mensajes", "courriel", "nachricht", "e-mail", "письмо", "почта", "メール", "이메일", "邮件",
    ]) {
        push_u("comms");
    }

    // Academic
    if has_any(&[
        "अटेंडेंस", "उपस्थिति", "असाइनमेंट", "कॉलेज", "क्लास", "कक्षा",
        "അറ്റൻഡൻസ്", "ഹാജർ", "അസൈൻമെന്റ്", "കോളേജ്", "ക്ലാസ്",
        "வருகை", "வகுப்பு",
        "الحضور", "الجامعة", "واجب",
        "asistencia", "tarea escolar", "présence", "anwesenheit", "посещаемость", "出席", "출석", "出勤",
    ]) {
        push_u("academic");
    }

    // Career / Jobs
    if has_any(&[
        "नौकरी", "जॉब", "इंटर्नशिप", "रिज्यूमे", "आवेदन",
        "ജോലി", "ഇന്റേൺഷിപ്പ്", "റെസ്യൂമെ", "അപേക്ഷ",
        "வேலை", "பணி",
        "وظيفة", "عمل", "سيرة ذاتية",
        "empleo", "trabajo", "pasantía", "currículum", "emploi", "lebenslauf", "работа", "вакансия", "求人", "채용", "工作",
    ]) {
        push_u("career");
    }

    // Planner / Tasks / Reminders / Memory
    if has_any(&[
        "टास्क", "काम", "याद दिला", "याद रख", "रिमाइंडर", "अलार्म", "भूल",
        "ടാസ്ക്", "ഓർമ്മ", "ഓർമ്മിപ്പ", "മറക്ക", "റിമൈൻഡർ", "yaad", "ormippikku",
        "நினைவூட்ட", "பணி",
        "تذكير", "ذكرني", "مهمة", "مهام", "تذكر",
        "tarea", "tareas", "recordatorio", "recuerda", "recuérdame", "rappel", "tâche", "souviens",
        "aufgabe", "erinnerung", "erinnere", "lembrete", "задача", "напомни", "リマインダー", "タスク", "알림", "할일", "提醒", "任务",
    ]) {
        push_u("planner");
    }

    // Security / Scam / Verification RAG
    if has_any(&[
        "स्कैम", "धोखाधड़ी", "फर्जी", "सत्यापित", "असली", "सुरक्षित",
        "തട്ടിപ്പ്", "വ്യാജ", "സുരക്ഷിത", "സത്യം",
        "احتيال", "آمن", "تحقق",
        "estafa", "fraude", "seguro", "arnaque", "betrug", "мошенничество", "詐欺", "사기", "诈骗",
    ]) {
        push_u("security_rag");
    }

    // Research / Web Search
    if has_any(&[
        "खोज", "गूगल", "सर्च", "ढूंढ", "जानकारी", "समाचार",
        "തിരയൂ", "ഗൂഗിൾ", "വിവരങ്ങൾ", "വാർത്ത",
        "ابحث", "بحث", "جوجل",
        "busca", "buscar", "investiga", "cherche", "suche", "найди", "поиск", "検索", "검색", "搜索",
    ]) {
        push_u("research");
    }

    // Perception (Voice / Image / Audio / OCR)
    if has_any(&[
        "आवाज", "आवाज़", "ऑडियो", "वॉइस", "तस्वीर", "फोटो", "स्क्रीनशॉट",
        "ശബ്ദം", "വോയ്സ്", "ഓഡിയോ", "ചിത്രം", "ഫോട്ടോ",
        "صوت", "صورة", "لقطة",
        "voz", "áudio", "foto", "imagen", "voix", "stimme", "голос", "音声", "음성", "语音",
    ]) {
        push_u("perception");
    }

    out
}

/// Detects non-English greetings/casual pleasantries for localized offline fallback replies.
pub fn localize_offline_greeting(lang: &LanguageInfo, user_name: &str, english_default: &str) -> String {
    match lang.code.as_str() {
        "hi" => format!(
            "नमस्ते {}! बताइए, आज मैं आपकी क्या मदद कर सकता हूँ — ईमेल, लिंक्डइन, रिमाइंडर या पढ़ाई से जुड़ा कोई काम?",
            user_name
        ),
        "ml" => format!(
            "നമസ്കാരം {}! ഇന്ന് ഞാൻ എന്താണ് സഹായിക്കേണ്ടത് — ഇമെയിൽ, ലിങ്ക്ഡ്ഇൻ, റിമൈൻഡർ, അതോ അറ്റൻഡൻസ് നോക്കണോ?",
            user_name
        ),
        "ta" => format!(
            "வணக்கம் {}! இன்று நான் உங்களுக்கு என்ன உதவ வேண்டும் — மின்னஞ்சல், நினைவூட்டல் அல்லது பணிகள்?",
            user_name
        ),
        "es" => format!(
            "¡Hola, {}! ¿En qué te ayudo hoy — correos, recordatorios, tareas o vacantes?",
            user_name
        ),
        "fr" => format!(
            "Salut {} ! Comment puis-je t'aider aujourd'hui — e-mails, rappels, tâches ou candidatures ?",
            user_name
        ),
        "de" => format!(
            "Hallo {}! Wobei kann ich dir heute helfen — E-Mails, Erinnerungen, Aufgaben oder Bewerbungen?",
            user_name
        ),
        "ar" => format!(
            "أهلاً {}! كيف يمكنني مساعدتك اليوم — البريد، المهام، التذكيرات أم البحث عن وظائف؟",
            user_name
        ),
        "pt" => format!(
            "Olá, {}! Como posso ajudar hoje — e-mails, lembretes, tarefas ou vagas?",
            user_name
        ),
        "ja" => format!(
            "こんにちは、{}さん！今日はメール、リマインダー、タスク、それとも求人チェックのどれをお手伝いしましょうか？",
            user_name
        ),
        "ko" => format!(
            "안녕하세요, {}님! 오늘 이메일, 리마인더, 할 일 또는 채용 정보 중 무엇을 도와드릴까요?",
            user_name
        ),
        "zh" => format!(
            "你好 {}！今天需要我帮你查看邮件、提醒、任务还是工作机会？",
            user_name
        ),
        "ru" => format!(
            "Привет, {}! Чем помочь сегодня — почтой, напоминаниями, задачами или вакансиями?",
            user_name
        ),
        _ => english_default.to_string(),
    }
}

/// Helper to parse JSON `{language, language_name, transcript}` cleanly from Gemini audio responses.
pub fn parse_structured_asr_output(raw: &str) -> (String, Option<String>) {
    let trimmed = raw.trim();
    let json_slice = trimmed
        .strip_prefix("```json")
        .or_else(|| trimmed.strip_prefix("```"))
        .map(|s| s.trim_end_matches("```").trim())
        .unwrap_or(trimmed);

    if let Ok(v) = serde_json::from_str::<Value>(json_slice) {
        if let Some(txt) = v.get("transcript").and_then(|x| x.as_str()) {
            let lang = v
                .get("language")
                .and_then(|x| x.as_str())
                .or_else(|| v.get("language_name").and_then(|x| x.as_str()))
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            return (txt.trim().to_string(), lang);
        }
    }
    (trimmed.to_string(), None)
}
