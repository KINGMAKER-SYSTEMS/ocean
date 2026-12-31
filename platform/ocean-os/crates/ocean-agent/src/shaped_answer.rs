//! Small calls whose answer Ocean reads itself. The model answers with JSON of a
//! given shape, so nothing is guessed from its words.

use std::future::Future;

use ocean_protocol::{
    AnswerShape, Context, FailureClass, Message, StreamOptions, ThinkingLevel, Usage,
};
use serde::de::DeserializeOwned;

use crate::{read_reply, AgentRuntime, Asker};

impl AgentRuntime {
    /// [`Self::complete_shaped`] with a thinking level for this one call; `None`
    /// leaves the request as it is. `call` is `(local_only, thinking)`.
    pub async fn complete_shaped_at<T: DeserializeOwned>(
        &self,
        model_spec: &str,
        system_prompt: &str,
        user_text: &str,
        shape: AnswerShape,
        call: (bool, Option<ThinkingLevel>),
        asker: Asker,
    ) -> anyhow::Result<(T, String)> {
        let (local_only, thinking) = call;
        let state = &self.state_for_one_call(model_spec, local_only).await?;
        let mut options = self.request_options(state, local_only, asker);
        options.reasoning = thinking;
        let ask = |ctx, options| async move {
            read_reply(self.stream_once(state, &ctx, &options).await?).await
        };
        let answer = shaped_answer(shape, system_prompt, user_text, options, ask).await?;
        Ok((answer.0, state.model.id.clone()))
    }
}

/// Ask for an answer of `shape`. The provider enforces it if it can. An answer that
/// is not one, or a provider that refuses to be asked like that, gets one more try.
pub(crate) async fn shaped_answer<T, Reply>(
    shape: AnswerShape,
    system: &str,
    user: &str,
    mut options: StreamOptions,
    ask: impl Fn(Context, StreamOptions) -> Reply,
) -> anyhow::Result<(T, Usage)>
where
    T: DeserializeOwned,
    Reply: Future<Output = anyhow::Result<(String, Usage)>>,
{
    let request = |user: String| Context {
        system_prompt: Some(format!(
            "{system}\n\nReply with only one JSON object that this JSON Schema allows:\n{}",
            shape.schema
        )),
        messages: vec![Message::user_text(user)],
        ..Default::default()
    };
    options.answer_shape = Some(shape.clone());
    let (again, before) = match ask(request(user.into()), options.clone()).await {
        Ok((reply, usage)) => match read(&reply) {
            Ok(answer) => return Ok((answer, usage)),
            Err(error) => (
                format!("{user}\n\n(Your last reply was not that JSON object: {error}.)"),
                usage,
            ),
        },
        Err(error) if is_bad_request(&error) => (user.into(), Usage::default()),
        Err(error) => return Err(error),
    };
    options.answer_shape = None;
    let (reply, mut usage) = ask(request(again), options).await?;
    usage.input += before.input;
    usage.output += before.output;
    // The parser quotes the reply, which must not reach a log.
    let answer = read(&reply).map_err(|_| anyhow::anyhow!("the answer has the wrong shape"))?;
    Ok((answer, usage))
}

/// The object in `reply`, also when the model put a fence or words around it.
fn read<T: DeserializeOwned>(reply: &str) -> serde_json::Result<T> {
    let object = reply.find('{').zip(reply.rfind('}'));
    let object = object.filter(|(start, end)| start < end);
    serde_json::from_str(object.map_or(reply, |(start, end)| &reply[start..=end]))
}

fn is_bad_request(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<ocean_protocol::Error>()
        .is_some_and(|error| error.failure().class == FailureClass::BadRequest)
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use serde::Deserialize;
    use serde_json::json;

    use super::*;

    #[derive(Debug, Deserialize, PartialEq)]
    struct Title {
        title: String,
    }

    type Script = Vec<Result<&'static str, u16>>;

    /// What comes of these replies, and whether each request named the shape.
    async fn ask(script: Script) -> (anyhow::Result<(Title, Usage)>, Vec<(bool, String)>) {
        let script = Mutex::new(script.into_iter());
        let asked = Mutex::new(Vec::new());
        let shape = AnswerShape {
            name: "title",
            schema: json!({"type": "object"}),
        };
        let reply = |context: Context, options: StreamOptions| {
            let text = format!("{:?}", context.messages);
            let shaped = options.answer_shape.is_some();
            asked.lock().unwrap().push((shaped, text));
            let reply = script.lock().unwrap().next().expect("one request too many");
            async move {
                match reply {
                    Ok(text) => Ok((
                        text.to_owned(),
                        Usage {
                            input: 10,
                            output: 1,
                            ..Default::default()
                        },
                    )),
                    Err(status) => Err(ocean_protocol::Error::ProviderError {
                        status,
                        body: "no".into(),
                    }
                    .into()),
                }
            }
        };
        let answer = shaped_answer(shape, "Name it.", "a chat", Default::default(), reply).await;
        (answer, asked.into_inner().unwrap())
    }

    #[tokio::test]
    async fn an_answer_of_the_wrong_shape_gets_one_more_try() {
        let (answer, asked) = ask(vec![Ok("```json\n{\"title\": \"A\"}\n```")]).await;
        assert_eq!(answer.unwrap().0.title, "A");
        assert_eq!(asked.len(), 1);

        let (answer, asked) = ask(vec![Ok("Title: A"), Ok("{\"title\": \"A\"}")]).await;
        let (title, usage) = answer.unwrap();
        assert_eq!((title.title.as_str(), usage.input), ("A", 20));
        assert_eq!([asked[0].0, asked[1].0], [true, false]);
        assert!(asked[1].1.contains("was not that JSON object"));

        let (answer, asked) = ask(vec![Ok("secret words"), Ok("{\"name\": \"secret\"}")]).await;
        assert!(!format!("{:#}", answer.unwrap_err()).contains("secret"));
        assert_eq!(asked.len(), 2);
    }

    #[tokio::test]
    async fn a_server_without_the_feature_is_asked_without_it() {
        let (answer, asked) = ask(vec![Err(400), Ok("{\"title\": \"A\"}")]).await;
        assert_eq!(answer.unwrap().0.title, "A");
        assert_eq!([asked[0].0, asked[1].0], [true, false]);
        // A limit is no reason to ask again.
        let (answer, asked) = ask(vec![Err(429)]).await;
        assert!(answer.is_err());
        assert_eq!(asked.len(), 1);
    }
}
