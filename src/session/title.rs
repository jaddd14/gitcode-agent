//! Local titles derived from the topic, never copied from the operator's prompt.

use crate::provider::canonical::{Content, Message, Role};
use unicode_width::UnicodeWidthStr;

pub(super) fn valid(title: &str) -> bool {
    !title.is_empty()
        && title.len() <= 160
        && title.width() <= 48
        && !title.chars().any(|c| {
            c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
}

const TOPICS: &[(&[&str], &str, &str)] = &[
    (
        &["test", "tests", "тест", "тесты", "тестов", "тестирование"],
        "Tests",
        "Тесты",
    ),
    (
        &[
            "build",
            "compile",
            "compiler",
            "сборка",
            "сборку",
            "компиляция",
        ],
        "Build",
        "Сборка",
    ),
    (&["ci", "pipeline", "actions", "пайплайн"], "CI", "CI"),
    (
        &["release", "version", "релиз", "выпуск", "версия"],
        "Release",
        "Релиз",
    ),
    (
        &[
            "login",
            "auth",
            "oauth",
            "authentication",
            "вход",
            "авторизация",
        ],
        "Authentication",
        "Авторизация",
    ),
    (
        &["memory", "remember", "память", "памяти"],
        "Memory",
        "Память",
    ),
    (
        &["context", "compaction", "контекст", "контекста"],
        "Context",
        "Контекст",
    ),
    (
        &[
            "session",
            "resume",
            "chat",
            "сессия",
            "сессии",
            "чат",
            "чата",
        ],
        "Sessions",
        "Сессии",
    ),
    (
        &[
            "terminal",
            "tui",
            "cli",
            "terminalui",
            "терминал",
            "терминала",
            "интерфейс",
        ],
        "Terminal UI",
        "Интерфейс терминала",
    ),
    (
        &[
            "config",
            "configuration",
            "settings",
            "конфиг",
            "настройки",
            "настройку",
        ],
        "Configuration",
        "Настройки",
    ),
    (
        &[
            "deploy",
            "deployment",
            "docker",
            "kubernetes",
            "развертывание",
            "деплой",
        ],
        "Deployment",
        "Развёртывание",
    ),
    (
        &[
            "docs",
            "documentation",
            "readme",
            "документация",
            "документацию",
        ],
        "Documentation",
        "Документация",
    ),
    (
        &["database", "sql", "sqlite", "postgres", "база", "базу"],
        "Database",
        "База данных",
    ),
    (
        &[
            "network",
            "http",
            "api",
            "endpoint",
            "сеть",
            "запрос",
            "запросы",
        ],
        "API and networking",
        "API и сеть",
    ),
    (
        &[
            "performance",
            "latency",
            "slow",
            "скорость",
            "задержка",
            "медленно",
        ],
        "Performance",
        "Производительность",
    ),
    (
        &[
            "bug",
            "error",
            "failed",
            "failure",
            "panic",
            "ошибка",
            "ошибку",
            "падает",
        ],
        "Bug investigation",
        "Разбор ошибки",
    ),
];

/// A small, deliberately non-verbatim title vocabulary avoids copying paths,
/// secret-shaped arguments, code, or user content into the session picker.
pub(super) fn derive(message: &Message) -> Option<String> {
    if message.role != Role::User {
        return None;
    }
    let text = message.content.iter().find_map(|block| match block {
        Content::Text { text } if !text.trim().is_empty() => Some(text.as_str()),
        _ => None,
    })?;
    if text.trim_start().starts_with('/') || text.starts_with('[') {
        return None;
    }
    let words: Vec<_> = text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty() && word.len() <= 48)
        .take(120)
        .map(str::to_lowercase)
        .collect();
    let has = |set: &[&str]| words.iter().any(|word| set.contains(&word.as_str()));
    if words.is_empty()
        || words.iter().all(|word| {
            matches!(
                word.as_str(),
                "hi" | "hey"
                    | "hello"
                    | "thanks"
                    | "thank"
                    | "you"
                    | "ok"
                    | "please"
                    | "and"
                    | "привет"
                    | "спасибо"
                    | "здравствуйте"
                    | "пожалуйста"
                    | "ок"
                    | "да"
                    | "нет"
            )
        })
    {
        return None;
    }
    let ru = text
        .chars()
        .take(4000)
        .any(|c| matches!(c, 'А'..='я' | 'ё' | 'Ё'));
    if has(&[
        "provider",
        "providers",
        "провайдер",
        "провайдера",
        "провайдеров",
    ]) && has(&["token", "токен", "ключ"])
        && has(&[
            "switch",
            "switching",
            "switches",
            "change",
            "смене",
            "переключения",
            "переключении",
        ])
    {
        return Some(
            if ru {
                "Токен сбрасывается при смене провайдера"
            } else {
                "Token reset when switching providers"
            }
            .into(),
        );
    }
    let topic = TOPICS.iter().find(|(words, _, _)| has(words));
    if topic.is_none() && words.len() < 3 {
        return None;
    }
    let verb = if has(&["fix", "repair", "resolve", "исправь", "почини", "исправить"])
    {
        if ru {
            "Исправление"
        } else {
            "Fix"
        }
    } else if has(&["add", "implement", "create", "добавь", "реализуй", "создай"])
    {
        if ru {
            "Разработка"
        } else {
            "Implement"
        }
    } else if has(&["review", "audit", "check", "проверь", "ревью", "аудит"]) {
        if ru {
            "Проверка"
        } else {
            "Review"
        }
    } else if has(&["explain", "why", "how", "объясни", "почему", "как"]) {
        if ru {
            "Объяснение"
        } else {
            "Explain"
        }
    } else {
        ""
    };
    let subject = topic.map_or(
        if ru {
            "Работа над проектом"
        } else {
            "Project work"
        },
        |(_, en, local)| if ru { *local } else { *en },
    );
    Some(if verb.is_empty() {
        subject.into()
    } else {
        format!("{verb} · {subject}")
    })
}
