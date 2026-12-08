//! The ElevenLabs Scribe call: what is sent and what comes back. Nothing here reaches the network.

use std::sync::Mutex;

use h3_builder::elevenlabs::{transcribe_words, Failure, Reply, Request, SendFuture, Transport};
use serde_json::json;

struct Scripted {
    seen: Mutex<Option<Request>>,
    answer: Result<Vec<u8>, u16>,
}

impl Transport for Scripted {
    fn send(&self, request: Request, _limit: usize) -> SendFuture<'_> {
        *self.seen.lock().unwrap() = Some(request);
        let answer = match &self.answer {
            Ok(body) => Ok(Reply { body: body.clone(), content_type: None }),
            Err(code) => Err(Failure::Status { code: *code, body: br#"{"detail": {"status": "quota_exceeded", "message": "sk-secret"}}"#.to_vec() }),
        };
        Box::pin(async move { answer })
    }
}

#[tokio::test]
async fn only_words_come_back_and_errors_hide_the_key() {
    let reply = json!({"words": [{"text": "hold", "start": 1.0, "end": 1.5, "type": "word"}, {"text": " ", "start": 1.5, "end": 1.6, "type": "spacing"}]});
    let http = Scripted { seen: Mutex::new(None), answer: Ok(reply.to_string().into_bytes()) };
    let words = transcribe_words(&http, "sk-secret", b"MP3".to_vec()).await.unwrap();
    assert_eq!(words, vec![json!({"text": "hold", "start": 1.0, "end": 1.5})]);
    let sent = http.seen.lock().unwrap().clone().unwrap();
    assert_eq!(sent.url, "https://api.elevenlabs.io/v1/speech-to-text");
    let body = String::from_utf8_lossy(sent.body.as_deref().unwrap()).into_owned();
    assert!(body.contains("name=\"model_id\"\r\n\r\nscribe_v2") && body.contains("filename=\"vocals.mp3\""));

    let http = Scripted { seen: Mutex::new(None), answer: Err(401) };
    assert_eq!(transcribe_words(&http, "sk-secret", Vec::new()).await.unwrap_err(), "The ElevenLabs account is out of credits");
}
