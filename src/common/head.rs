use actix_web::{
    body::{BodySize, BoxBody, MessageBody},
    dev::{Service, ServiceRequest, ServiceResponse},
    http::Method,
    web::Bytes,
    Error,
};
use std::{
    convert::Infallible,
    future::Future,
    pin::Pin,
    task::{Context, Poll},
};

// Stands for a body that isn't sent, but whose size is known
struct Unsent(BodySize);

impl MessageBody for Unsent {
    type Error = Infallible;

    fn size(&self) -> BodySize {
        self.0
    }

    fn poll_next(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
    ) -> Poll<Option<Result<Bytes, Self::Error>>> {
        Poll::Ready(None)
    }
}

// Answers HEAD as if it were GET, but without the body. Monitors and feed readers use it
pub(crate) fn head<S, B>(
    mut req: ServiceRequest,
    app: &S,
) -> impl Future<Output = Result<ServiceResponse<BoxBody>, Error>>
where
    S: Service<ServiceRequest, Response = ServiceResponse<B>, Error = Error>,
    B: MessageBody + 'static,
{
    let is_head = req.method() == Method::HEAD;
    if is_head {
        req.head_mut().method = Method::GET;
    }

    let answer = app.call(req);
    async move {
        Ok(answer.await?.map_body(|_, body| {
            if is_head {
                // The real one is dropped here, so a video isn't downloaded for nothing
                BoxBody::new(Unsent(body.size()))
            } else {
                body.boxed()
            }
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use actix_web::{rt, web, App, HttpServer};

    #[actix_web::test]
    async fn sends_everything_but_the_body() {
        let server = HttpServer::new(|| {
            App::new()
                .wrap_fn(head)
                .route("/", web::get().to(|| async { "hello" }))
        })
        .workers(1)
        .bind("127.0.0.1:0")
        .unwrap();
        let url = format!("http://{}", server.addrs()[0]);
        rt::spawn(server.run());

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        // More than once, as something left in the connection would break the next answer
        for _ in 0..3 {
            let resp = client.head(&url).send().await.unwrap();
            assert_eq!(resp.status(), 200);
            assert_eq!(resp.headers()["content-length"], "5");
            assert_eq!(resp.bytes().await.unwrap().len(), 0);

            let resp = client.get(&url).send().await.unwrap();
            assert_eq!(resp.text().await.unwrap(), "hello");
        }
        let resp = client.head(format!("{url}/no")).send().await.unwrap();
        assert_eq!(resp.status(), 404);
        let resp = client.post(&url).send().await.unwrap();
        assert_ne!(resp.status(), 200);
    }
}
