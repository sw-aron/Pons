//! Owner controls for independent conversations. Never resolve a card by
//! project, title, or numeric ID alone.
use super::*;

const MAX_QUESTION_BYTES: usize = 32 * 1024;

fn receipt(thread: &Thread, card: &approvals::Approval) -> String {
    fingerprint(&json!([thread.thread_id, thread.repo, "approval", card]).to_string())
}

fn can_allow(thread: &Thread, card: &approvals::Approval, held: bool) -> bool {
    !held
        && !thread.archived
        && (card.category != approvals::QUESTION
            || card.input.to_string().len() <= MAX_QUESTION_BYTES)
}

pub(super) fn binding(thread: &Thread, card: &approvals::Approval, held: bool) -> Value {
    json!({"thread_id":thread.thread_id, "receipt":receipt(thread,card),"can_allow":can_allow(thread,card,held)})
}

pub(super) fn handle(
    root: &Path,
    op: Operation,
    actor: Option<&str>,
    thread: &Thread,
) -> Result<Value, String> {
    if let Some(by) = actor
        && !by
            .parse::<pons_core::Actor>()
            .is_ok_and(|a| a.kind == pons_core::ActorKind::Human)
    {
        return Err("owner device required".into());
    }
    let state = checked_state(root)?;
    let pending = approvals::pending(&state);
    let held = checkpoint::held(root)?;
    match op {
        Operation::Waiting { thread_id } => {
            const LIMIT: usize = 16;
            let cards:Vec<_>=pending.iter().take(LIMIT).map(|a|{
                let question = a.category==approvals::QUESTION;
                let input=(question && a.input.to_string().len()<=MAX_QUESTION_BYTES).then_some(&a.input);
                json!({"id":a.id,"receipt":receipt(thread,a),"category":a.category,"tool":a.tool,
                    "summary":a.summary,"requester":a.requester,"lane":a.lane,
                    "created_at":a.created_at,"expires_at":a.expires_at,"input":input,
                    "can_allow":!held && !thread.archived && (!question || input.is_some())})
            }).collect();
            Ok(
                json!({"thread_id":thread_id,"host_now":now_ms(),"approvals":cards,"truncated":pending.len()>LIMIT}),
            )
        }
        Operation::Answer {
            thread_id,
            id,
            receipt: shown,
            allow,
            answers,
        } => {
            let card = pending
                .iter()
                .find(|a| a.id == id && receipt(thread, a) == shown)
                .ok_or("request changed or expired")?;
            if allow && !can_allow(thread, card, held) {
                return Err("request cannot be approved".into());
            }
            let result = approvals::answer_exact(
                root,
                &approvals::ApprovalAnswer {
                    id,
                    asked_at: Some(card.created_at),
                    by: actor.map(str::to_owned),
                    allow,
                    answers,
                    ..Default::default()
                },
                Some(card),
            )?;
            Ok(json!({"thread_id":thread_id,"id":id,"status":result.status}))
        }
        _ => unreachable!(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_require_the_displayed_card_and_current_access() {
        let _guard = crate::chat::tests::general_lock();
        crate::chat::tests::temp_home();
        let repo = tempfile::tempdir().unwrap();
        let path = registry::add(repo.path(), None).unwrap().path;
        let create = || {
            let chat = serve(Operation::Create {
                request_id: new_session_id(),
                repo: Some(path.clone()),
                message: None,
            })
            .unwrap();
            let id = chat["thread_id"].as_str().unwrap().to_owned();
            let root = registry::pons_home().join("threads").join(&id);
            (id, root)
        };
        let (a, root) = create();
        let (b, other) = create();
        let card = approvals::request(
            &root,
            &approvals::ApprovalRequest {
                category: "tool".into(),
                requester: "chat".into(),
                tool: "Fixture".into(),
                summary: "Test".into(),
                input: json!({"private":"marker"}),
                ..Default::default()
            },
        )
        .unwrap();
        update(&other, |chat| {
            chat.state.last_approval = card.id;
            chat.state.approvals.push(card.clone());
            Ok(())
        })
        .unwrap();
        let waiting = |thread_id: &String| {
            serve(Operation::Waiting {
                thread_id: thread_id.clone(),
            })
            .unwrap()
        };
        let view = waiting(&a);
        let displayed = || {
            serve(Operation::Open {
                thread_id: a.clone(),
                since: Some(u64::MAX),
            })
            .unwrap()["log"]["status"]["approvals"][0]
                .clone()
        };
        let shown = displayed();
        assert_eq!(shown["input"]["private"], "marker");
        assert_eq!(
            shown["thread_request"]["receipt"],
            view["approvals"][0]["receipt"]
        );
        assert_eq!(shown["thread_request"]["thread_id"], a);
        assert_eq!(shown["thread_request"]["can_allow"], true);
        assert!(!view.to_string().contains("marker"));
        let answer = |id: &String, allow: bool| Operation::Answer {
            thread_id: id.clone(),
            id: card.id,
            receipt: view["approvals"][0]["receipt"].as_str().unwrap().into(),
            allow,
            answers: None,
        };
        assert!(serve(answer(&b, true)).is_err());
        assert!(dispatch(answer(&a, true), None, Some("human:test"), &|_| false).is_err());
        assert!(dispatch(answer(&a, true), None, Some("agent:test"), &|_| true).is_err());
        serve(Operation::Hold {
            thread_id: a.clone(),
        })
        .unwrap();
        assert!(serve(answer(&a, true)).is_err());
        assert_eq!(waiting(&a)["approvals"][0]["can_allow"], false);
        assert_eq!(displayed()["thread_request"]["can_allow"], false);
        assert_eq!(serve(answer(&a, false)).unwrap()["status"], "denied");
        assert!(serve(answer(&a, false)).is_err());
        assert_eq!(waiting(&b)["approvals"].as_array().unwrap().len(), 1);
        update(&other, |chat| {
            chat.state.approvals[0].input = json!({"private":"changed"});
            Ok(())
        })
        .unwrap();
        let stale = approvals::ApprovalAnswer {
            id: card.id,
            allow: true,
            ..Default::default()
        };
        assert!(approvals::answer_exact(&other, &stale, Some(&card)).is_err());
        assert_eq!(waiting(&b)["approvals"].as_array().unwrap().len(), 1);
    }
}
