use crate::{ApprovalId, ApprovalRequest, Choice, Question, Reply};
use serde_json::{json, Map, Value};
use std::io;

/// The composer can render strings and single- or multiple-choice fields.
/// `provider` names the agent asking.
pub(crate) fn request(message: &Value, session: &str, provider: &str) -> Option<ApprovalRequest> {
    let params = &message["params"];
    if session.is_empty() || params["sessionId"] != session || params["mode"] != "form" {
        return None;
    }
    let properties = params["requestedSchema"]["properties"].as_object()?;
    let questions: Vec<_> = properties
        .iter()
        .map(|(key, field)| {
            if field["writeOnly"] == true || field["format"] == "password" {
                return None;
            }
            let (multiple, custom, values) = match field["type"].as_str()? {
                "string" => match field.get("enum") {
                    Some(values) => (
                        false,
                        false,
                        values
                            .as_array()?
                            .iter()
                            .map(Value::as_str)
                            .collect::<Option<Vec<_>>>()?,
                    ),
                    None => (false, true, vec![]),
                },
                "array" if field["items"]["type"] == "string" => (
                    true,
                    false,
                    field["items"]["enum"]
                        .as_array()?
                        .iter()
                        .map(Value::as_str)
                        .collect::<Option<Vec<_>>>()?,
                ),
                _ => return None,
            };
            if !custom && values.is_empty() {
                return None;
            }
            let header = field["title"].as_str().unwrap_or(key);
            Some(Question {
                header: header.into(),
                text: field["description"].as_str().unwrap_or(header).into(),
                options: values
                    .into_iter()
                    .map(|value| Choice {
                        label: value.into(),
                        description: String::new(),
                    })
                    .collect(),
                multiple,
                custom,
                secret: false,
                key: key.clone(),
            })
        })
        .collect::<Option<_>>()?;
    if questions.is_empty() {
        return None;
    }
    Some(ApprovalRequest {
        id: ApprovalId(message["id"].clone()),
        tool: format!("{provider} question"),
        summary: params["message"].as_str().unwrap_or_default().into(),
        questions,
        needs: vec![],
        reply: Reply::AcpForm,
    })
}

pub(crate) fn response(
    request: &ApprovalRequest,
    answers: Option<&[Vec<String>]>,
) -> io::Result<Value> {
    if request.reply != Reply::AcpForm {
        return Err(io::Error::other("This is not an agent's question"));
    }
    let Some(answers) = answers else {
        return Ok(json!({ "action": "cancel" }));
    };
    if request.questions.len() != answers.len() {
        return Err(io::Error::other(
            "Answer every question before submitting",
        ));
    }
    let mut content = Map::new();
    for (question, values) in request.questions.iter().zip(answers) {
        if values.is_empty()
            || (!question.multiple && values.len() != 1)
            || (!question.custom
                && values
                    .iter()
                    .any(|value| !question.options.iter().any(|option| &option.label == value)))
        {
            return Err(io::Error::other(
                "Choose a valid answer for each question",
            ));
        }
        let value = if question.multiple {
            json!(values)
        } else {
            json!(values[0])
        };
        content.insert(question.key.clone(), value);
    }
    Ok(json!({ "action": "accept", "content": content }))
}
