//! What `keepassxc-cli export` answers with: the whole file as XML.

use base64::{engine::general_purpose::STANDARD as BASE64, Engine};
use roxmltree::{Document, Node};
use zeroize::Zeroizing;

use crate::model::clean_url;
use crate::{Error, Item, ItemKind, ItemSummary, Result};

const TITLE: &str = "Title";
const USERNAME: &str = "UserName";
const PASSWORD: &str = "Password";
const URL: &str = "URL";
const NOTES: &str = "Notes";
const KNOWN: [&str; 5] = [TITLE, USERNAME, PASSWORD, URL, NOTES];

/// Where the seed of one-time codes is, in the order of preference: of
/// KeePassXC, KeePass itself, and its plugins.
const SEEDS: [&str; 4] = [
    "otp",
    "TimeOtp-Secret-Base32",
    "TOTP Seed",
    "TimeOtp-Secret",
];

struct Value {
    name: String,
    text: Zeroizing<String>,
    protected: bool,
}

struct Entry {
    id: String,
    /// Names of the groups it is in, without the one all are in.
    folder: Option<String>,
    values: Vec<Value>,
    earlier: Vec<Zeroizing<String>>,
    attachments: Vec<String>,
}

/// Every entry that is not in the recycle bin.
pub(super) struct Vault(Vec<Entry>);

fn child<'a>(node: Node<'a, 'a>, name: &str) -> Option<Node<'a, 'a>> {
    node.children().find(|child| child.has_tag_name(name))
}

fn text<'a>(node: Node<'a, 'a>, name: &str) -> &'a str {
    let child = child(node, name);
    child.and_then(|child| child.text()).unwrap_or_default()
}

fn all<'a>(node: Node<'a, 'a>, name: &'static str) -> impl Iterator<Item = Node<'a, 'a>> {
    let children = node.children();
    children.filter(move |child| child.has_tag_name(name))
}

/// `AAAAAAAAAAAAAAAAAAAAEQ==` as `00000000-0000-0000-0000-000000000011`.
fn uuid(text: &str) -> Option<String> {
    let bytes = BASE64.decode(text.trim()).ok()?;
    if bytes.len() != 16 {
        return None;
    }
    let mut id: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    for at in [20, 16, 12, 8] {
        id.insert(at, '-');
    }
    Some(id)
}

fn values(entry: Node) -> Vec<Value> {
    let strings = all(entry, "String");
    let value = |string| {
        let value = child(string, "Value")?;
        let mark = |name| value.attribute(name) == Some("True");
        Some(Value {
            name: text(string, "Key").into(),
            text: Zeroizing::new(value.text().unwrap_or_default().into()),
            protected: mark("ProtectInMemory") || mark("Protected"),
        })
    };
    strings.filter_map(value).collect()
}

fn entry(node: Node, folder: Option<String>) -> Option<Entry> {
    let values = values(node);
    let password = |values: &[Value]| {
        let password = values.iter().find(|value| value.name == PASSWORD);
        password.map(|value| value.text.clone())
    };
    let current = password(&values);
    let history = child(node, "History").into_iter();
    let history = history.flat_map(|history| all(history, "Entry"));
    let mut earlier: Vec<_> = history
        .filter_map(|old| password(&self::values(old)))
        .filter(|old| Some(old) != current.as_ref())
        .collect();
    earlier.sort_unstable_by(|a, b| a.as_str().cmp(b));
    earlier.dedup();
    Some(Entry {
        id: uuid(text(node, "UUID"))?,
        folder,
        values,
        earlier,
        attachments: all(node, "Binary")
            .map(|binary| text(binary, "Key").to_string())
            .collect(),
    })
}

impl Vault {
    pub fn read(xml: &str) -> Result<Self> {
        let other_form = || {
            // The text of the error may quote what it is about.
            Error::Failed("\"keepassxc-cli\" gave an answer of another form".into())
        };
        let document = Document::parse(xml).map_err(|_| other_form())?;
        let file = document.root_element();
        let root = child(file, "Root").and_then(|root| child(root, "Group"));
        let root = root.ok_or_else(other_form)?;
        let bin = child(file, "Meta").map(|meta| text(meta, "RecycleBinUUID"));
        let bin = bin.filter(|bin| !bin.is_empty());
        let mut entries = Vec::new();
        let mut groups = vec![(root, None::<String>)];
        while let Some((group, folder)) = groups.pop() {
            entries.extend(all(group, "Entry").filter_map(|node| entry(node, folder.clone())));
            for inner in all(group, "Group") {
                if Some(text(inner, "UUID")) == bin {
                    continue;
                }
                let name = text(inner, "Name");
                let folder = match &folder {
                    Some(outer) => format!("{outer}/{name}"),
                    None => name.to_string(),
                };
                groups.push((inner, Some(folder)));
            }
        }
        Ok(Self(entries))
    }

    pub fn summaries(&self) -> Vec<ItemSummary> {
        self.0.iter().map(|entry| self.summary(entry)).collect()
    }

    pub fn item(&self, id: &str) -> Option<Item> {
        let entry = self.0.iter().find(|entry| entry.id == id)?;
        Some(self.content(entry))
    }

    pub fn items(&self) -> impl Iterator<Item = Item> + '_ {
        self.0.iter().map(|entry| self.content(entry))
    }

    /// The value of a field, and whether it is a secret of another entry. A
    /// whole value may refer to one, as in
    /// `{REF:P@I:46C9B1FFBD4ABC4BBB260C6190BAD20C}`.
    fn value<'a>(&'a self, entry: &'a Entry, name: &str) -> Option<(&'a str, bool)> {
        let mut text = entry.get(name)?.text.as_str();
        let mut secret = false;
        // One may refer to the next, and the last to the first.
        for _ in 0..5 {
            let Some(next) = self.referred(text) else {
                break;
            };
            text = &next.text;
            secret |= next.protected || next.name == PASSWORD || next.name == NOTES;
        }
        Some((text, secret))
    }

    fn referred(&self, text: &str) -> Option<&Value> {
        let inner = text.trim().strip_prefix("{REF:")?.strip_suffix('}')?;
        let (field, id) = inner.split_once("@I:")?;
        let field = match field {
            "T" => TITLE,
            "U" => USERNAME,
            "P" => PASSWORD,
            "A" => URL,
            "N" => NOTES,
            _ => return None,
        };
        let same = |entry: &&Entry| entry.id.replace('-', "").eq_ignore_ascii_case(id);
        self.0.iter().find(same)?.get(field)
    }

    /// What everybody may see. A reference to a secret stays one.
    fn public(&self, entry: &Entry, name: &str) -> Option<String> {
        let text = match self.value(entry, name)? {
            (_, true) => entry.get(name)?.text.as_str(),
            (text, false) => text,
        };
        (!text.trim().is_empty()).then(|| text.to_string())
    }

    fn summary(&self, entry: &Entry) -> ItemSummary {
        let text = |name: &str| self.public(entry, name);
        let has_login = [USERNAME, PASSWORD, URL]
            .into_iter()
            .any(|name| text(name).is_some());
        ItemSummary {
            id: entry.id.clone(),
            name: text(TITLE).unwrap_or_default(),
            kind: if has_login || text(NOTES).is_none() {
                ItemKind::Login
            } else {
                ItemKind::Note
            },
            username: text(USERNAME),
            urls: text(URL)
                .and_then(|url| clean_url(&url))
                .into_iter()
                .collect(),
            folder: entry.folder.clone(),
        }
    }

    fn content(&self, entry: &Entry) -> Item {
        let mut item = Item::new(self.summary(entry));
        let text = |name: &str| self.value(entry, name).map(|(text, _)| text);
        match self.value(entry, USERNAME) {
            Some((secret, true)) => item.secret("username", Some(secret)),
            _ => item.text("username", item.summary.username.clone().as_deref()),
        }
        item.secret("password", text(PASSWORD));
        item.secret("notes", text(NOTES));
        for name in SEEDS {
            let seed = entry.get(name).map(|value| value.text.as_str());
            // The plain one is text, not base32.
            if item.totp.is_none() && name != "TimeOtp-Secret" {
                item.set_totp(seed);
            } else {
                item.secret(name, seed);
            }
        }
        let others = entry.values.iter().filter(|value| {
            let name = value.name.as_str();
            !KNOWN.contains(&name) && !SEEDS.contains(&name)
        });
        for value in others {
            let Some((text, secret)) = self.value(entry, &value.name) else {
                continue;
            };
            let hidden = secret || value.protected || value.name.starts_with("KPEX_PASSKEY");
            item.custom(&value.name, Some(text), hidden);
        }
        for old in &entry.earlier {
            item.secret("earlier password", Some(old));
        }
        item.attachments.clone_from(&entry.attachments);
        item
    }
}

impl Entry {
    fn get(&self, name: &str) -> Option<&Value> {
        self.values.iter().find(|value| value.name == name)
    }
}
