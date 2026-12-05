//! Zero-leakage SMF Private Message splitter (`pm_conversations` / `pm_participants`).
//!
//! Ensures:
//! 1. Non-BCC recipients sharing the exact same non-BCC participant set inside an `id_pm_head`
//!    thread stay grouped together cleanly.
//! 2. Any participant addition/removal mid-thread splits into a separate conversation so
//!    new participants never see prior history and removed participants never see later replies.
//! 3. Every `bcc = 1` recipient receives an isolated 2-party conversation `(sender, recipient)`.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::net::IpAddr;

use bw_core::types::BodyFormat;
use bw_import::ir::{
    ImportPmConversation, ImportPmConversationLabel, ImportPmLabel, ImportPmMessage,
    ImportPmParticipant,
};
use chrono::{DateTime, Utc};

#[derive(Debug, Clone)]
pub struct RawSmfPm {
    pub id_pm: i64,
    pub id_pm_head: i64,
    pub id_member_from: i64,
    pub from_name: String,
    pub created_at: DateTime<Utc>,
    pub subject: String,
    pub body: String,
    pub ip_addr: Option<IpAddr>,
}

#[derive(Debug, Clone)]
pub struct RawSmfPmRecipient {
    pub id_pm: i64,
    pub id_member: i64,
    pub bcc: bool,
    pub is_read: bool,
    pub deleted: bool,
}

#[derive(Debug, Clone)]
pub struct RawSmfPmLabel {
    pub id_label: i64,
    pub id_member: i64,
    pub name: String,
}

#[derive(Debug, Clone)]
pub struct RawSmfPmLabeledMsg {
    pub id_label: i64,
    pub id_pm: i64,
    pub id_member: i64,
}

#[derive(Debug, Default)]
pub struct SplitPmOutput {
    pub conversations: Vec<ImportPmConversation>,
    pub participants: Vec<ImportPmParticipant>,
    pub messages: Vec<ImportPmMessage>,
    pub labels: Vec<ImportPmLabel>,
    pub conversation_labels: Vec<ImportPmConversationLabel>,
}

struct AccPartState {
    last_read_pm_id: i64,
    any_undeleted: bool,
}

struct AccConv {
    id: i64,
    subject: String,
    created_by: Option<i64>,
    created_at: DateTime<Utc>,
    participants: BTreeMap<i64, AccPartState>,
}

#[must_use]
pub fn split_smf_pms(
    messages: &[RawSmfPm],
    recipients: &[RawSmfPmRecipient],
    labels: &[RawSmfPmLabel],
    labeled_msgs: &[RawSmfPmLabeledMsg],
    start_conv_id: i64,
    start_msg_id: i64,
) -> SplitPmOutput {
    let mut recips_by_pm: HashMap<i64, Vec<&RawSmfPmRecipient>> = HashMap::new();
    for r in recipients {
        recips_by_pm.entry(r.id_pm).or_default().push(r);
    }

    let mut convs: Vec<AccConv> = Vec::new();
    let mut conv_by_key: HashMap<(i64, Vec<i64>), usize> = HashMap::new();
    let mut out_msgs: Vec<ImportPmMessage> = Vec::new();
    // Tracks (id_pm, id_member) -> conversation_ids for label attachment.
    let mut pm_member_to_convs: HashMap<(i64, i64), Vec<i64>> = HashMap::new();

    let mut next_conv_id = start_conv_id.max(1);
    let mut next_synthetic_msg_id = start_msg_id.max(1);

    let mut sorted_msgs: Vec<&RawSmfPm> = messages.iter().collect();
    sorted_msgs.sort_by_key(|m| m.id_pm);

    for pm in sorted_msgs {
        let pm_recips = recips_by_pm
            .get(&pm.id_pm)
            .map(Vec::as_slice)
            .unwrap_or(&[]);

        // Non-BCC set S = sorted({ sender } U { r.id_member | !r.bcc })
        let mut visible_set: BTreeSet<i64> = BTreeSet::new();
        if pm.id_member_from > 0 {
            visible_set.insert(pm.id_member_from);
        }
        for r in pm_recips {
            if !r.bcc && r.id_member > 0 {
                visible_set.insert(r.id_member);
            }
        }

        // Preserve original PM id for the main non-BCC message row when possible;
        // BCC splits allocate distinct IDs above max original id_pm.
        if !visible_set.is_empty() {
            let set_vec: Vec<i64> = visible_set.iter().copied().collect();
            let head = if pm.id_pm_head > 0 {
                pm.id_pm_head
            } else {
                pm.id_pm
            };
            let key = (head, set_vec.clone());

            let conv_idx = if let Some(&idx) = conv_by_key.get(&key) {
                idx
            } else {
                let cid = next_conv_id;
                next_conv_id += 1;
                let idx = convs.len();
                convs.push(AccConv {
                    id: cid,
                    subject: pm.subject.clone(),
                    created_by: (pm.id_member_from > 0).then_some(pm.id_member_from),
                    created_at: pm.created_at,
                    participants: BTreeMap::new(),
                });
                conv_by_key.insert(key, idx);
                idx
            };

            let conv_id = convs[conv_idx].id;
            for &uid in &set_vec {
                pm_member_to_convs
                    .entry((pm.id_pm, uid))
                    .or_default()
                    .push(conv_id);
                let recip_opt = pm_recips.iter().find(|r| !r.bcc && r.id_member == uid);
                let is_sender = uid == pm.id_member_from;
                let (is_read, is_deleted) = match recip_opt {
                    Some(r) => (r.is_read || is_sender, r.deleted),
                    None => (is_sender, false),
                };
                let entry = convs[conv_idx]
                    .participants
                    .entry(uid)
                    .or_insert(AccPartState {
                        last_read_pm_id: 0,
                        any_undeleted: false,
                    });
                if is_read && pm.id_pm > entry.last_read_pm_id {
                    entry.last_read_pm_id = pm.id_pm;
                }
                if !is_deleted {
                    entry.any_undeleted = true;
                }
            }

            let msg_id = if pm.id_pm >= next_synthetic_msg_id {
                next_synthetic_msg_id = pm.id_pm + 1;
                pm.id_pm
            } else {
                let id = next_synthetic_msg_id;
                next_synthetic_msg_id += 1;
                id
            };

            out_msgs.push(ImportPmMessage {
                id: msg_id,
                conversation_id: conv_id,
                sender_id: (pm.id_member_from > 0).then_some(pm.id_member_from),
                sender_name_snapshot: pm.from_name.clone(),
                body_raw: pm.body.clone(),
                body_format: BodyFormat::SmfBbcode,
                ip_addr: pm.ip_addr,
                created_at: pm.created_at,
            });
        }

        // Isolated single-message conversation for each BCC recipient so recipients stay invisible to peers.
        for r in pm_recips.iter().filter(|r| r.bcc && r.id_member > 0) {
            let cid = next_conv_id;
            next_conv_id += 1;
            let msg_id = next_synthetic_msg_id;
            next_synthetic_msg_id += 1;

            let mut parts = BTreeMap::new();
            if pm.id_member_from > 0 {
                parts.insert(
                    pm.id_member_from,
                    AccPartState {
                        last_read_pm_id: msg_id,
                        any_undeleted: true,
                    },
                );
                pm_member_to_convs
                    .entry((pm.id_pm, pm.id_member_from))
                    .or_default()
                    .push(cid);
            }
            parts.insert(
                r.id_member,
                AccPartState {
                    last_read_pm_id: if r.is_read { msg_id } else { 0 },
                    any_undeleted: !r.deleted,
                },
            );
            pm_member_to_convs
                .entry((pm.id_pm, r.id_member))
                .or_default()
                .push(cid);

            convs.push(AccConv {
                id: cid,
                subject: pm.subject.clone(),
                created_by: (pm.id_member_from > 0).then_some(pm.id_member_from),
                created_at: pm.created_at,
                participants: parts,
            });

            out_msgs.push(ImportPmMessage {
                id: msg_id,
                conversation_id: cid,
                sender_id: (pm.id_member_from > 0).then_some(pm.id_member_from),
                sender_name_snapshot: pm.from_name.clone(),
                body_raw: pm.body.clone(),
                body_format: BodyFormat::SmfBbcode,
                ip_addr: pm.ip_addr,
                created_at: pm.created_at,
            });
        }
    }

    let mut out_convs = Vec::with_capacity(convs.len());
    let mut out_parts = Vec::new();
    for c in convs {
        out_convs.push(ImportPmConversation {
            id: c.id,
            subject: c.subject,
            created_by: c.created_by,
            created_at: c.created_at,
        });
        for (uid, state) in c.participants {
            out_parts.push(ImportPmParticipant {
                conversation_id: c.id,
                user_id: uid,
                last_read_pm_id: state.last_read_pm_id,
                is_deleted: !state.any_undeleted,
            });
        }
    }

    let out_labels: Vec<ImportPmLabel> = labels
        .iter()
        .enumerate()
        .map(|(i, l)| ImportPmLabel {
            id: l.id_label,
            user_id: l.id_member,
            name: l.name.clone(),
            color: None,
            sort_order: i32::try_from(i).unwrap_or(0),
        })
        .collect();

    let mut out_conv_labels = Vec::new();
    let mut seen_cl = BTreeSet::new();
    for lm in labeled_msgs {
        if let Some(cids) = pm_member_to_convs.get(&(lm.id_pm, lm.id_member)) {
            for &cid in cids {
                if seen_cl.insert((cid, lm.id_member, lm.id_label)) {
                    out_conv_labels.push(ImportPmConversationLabel {
                        conversation_id: cid,
                        user_id: lm.id_member,
                        label_id: lm.id_label,
                    });
                }
            }
        }
    }

    SplitPmOutput {
        conversations: out_convs,
        participants: out_parts,
        messages: out_msgs,
        labels: out_labels,
        conversation_labels: out_conv_labels,
    }
}
