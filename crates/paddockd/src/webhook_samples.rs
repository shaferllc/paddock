//! Sample webhook payloads for `paddock webhooks trigger` and the inbox's
//! "Send a test event" panel: realistic bodies, headers and signatures for a few
//! common provider events. The signing secret is supplied per trigger and never
//! stored; signing reuses the verifier's own functions in `webhooks.rs`.

use base64::Engine;
use serde_json::{json, Value};

pub struct Sample {
    pub provider: &'static str,
    pub event: &'static str,
    /// Provider JSON, with `__ID__` standing for a per-delivery unique suffix.
    pub body: &'static str,
}

const STRIPE_PAYMENT_INTENT_SUCCEEDED: &str = r#"{"id":"evt___ID__","object":"event","api_version":"2024-06-20","created":1730000000,"livemode":false,"pending_webhooks":1,"request":{"id":null,"idempotency_key":null},"type":"payment_intent.succeeded","data":{"object":{"id":"pi___ID__","object":"payment_intent","amount":2000,"amount_received":2000,"currency":"usd","customer":"cus_Q1w2E3r4T5y6","description":"Order #1042","latest_charge":"ch___ID__","payment_method":"pm_1Qabc","receipt_email":"jenny@example.com","status":"succeeded","metadata":{"order_id":"1042"}}}}"#;
const STRIPE_CHARGE_REFUNDED: &str = r#"{"id":"evt___ID__","object":"event","api_version":"2024-06-20","created":1730000000,"livemode":false,"pending_webhooks":1,"request":{"id":null,"idempotency_key":null},"type":"charge.refunded","data":{"object":{"id":"ch___ID__","object":"charge","amount":2000,"amount_captured":2000,"amount_refunded":2000,"currency":"usd","customer":"cus_Q1w2E3r4T5y6","paid":true,"refunded":true,"payment_intent":"pi___ID__","refunds":{"object":"list","data":[{"id":"re___ID__","object":"refund","amount":2000,"currency":"usd","reason":"requested_by_customer","status":"succeeded"}],"has_more":false}}}}"#;
const STRIPE_CHECKOUT_COMPLETED: &str = r#"{"id":"evt___ID__","object":"event","api_version":"2024-06-20","created":1730000000,"livemode":false,"pending_webhooks":1,"request":{"id":null,"idempotency_key":null},"type":"checkout.session.completed","data":{"object":{"id":"cs_test___ID__","object":"checkout.session","amount_subtotal":2000,"amount_total":2000,"currency":"usd","customer":"cus_Q1w2E3r4T5y6","customer_details":{"email":"jenny@example.com","name":"Jenny Rosen"},"client_reference_id":"1042","mode":"payment","payment_intent":"pi___ID__","payment_status":"paid","status":"complete","success_url":"https://example.com/success"}}}"#;
const STRIPE_INVOICE_PAID: &str = r#"{"id":"evt___ID__","object":"event","api_version":"2024-06-20","created":1730000000,"livemode":false,"pending_webhooks":1,"request":{"id":null,"idempotency_key":null},"type":"invoice.paid","data":{"object":{"id":"in___ID__","object":"invoice","amount_due":1500,"amount_paid":1500,"currency":"usd","customer":"cus_Q1w2E3r4T5y6","customer_email":"jenny@example.com","number":"A1B2C3D4-0001","paid":true,"status":"paid","subscription":"sub___ID__","hosted_invoice_url":"https://invoice.stripe.com/i/acct_1/test_1"}}}"#;
const STRIPE_SUBSCRIPTION_UPDATED: &str = r#"{"id":"evt___ID__","object":"event","api_version":"2024-06-20","created":1730000000,"livemode":false,"pending_webhooks":1,"request":{"id":null,"idempotency_key":null},"type":"customer.subscription.updated","data":{"object":{"id":"sub___ID__","object":"subscription","customer":"cus_Q1w2E3r4T5y6","status":"active","cancel_at_period_end":true,"current_period_start":1730000000,"current_period_end":1732592000,"items":{"object":"list","data":[{"id":"si_1","price":{"id":"price_pro_monthly","unit_amount":1500,"currency":"usd","recurring":{"interval":"month"}},"quantity":1}]}},"previous_attributes":{"cancel_at_period_end":false}}}"#;

const GITHUB_PUSH: &str = r#"{"ref":"refs/heads/main","before":"0000000000000000000000000000000000000000","after":"1234567890abcdef1234567890abcdef12345678","created":false,"deleted":false,"forced":false,"compare":"https://github.com/octocat/hello-world/compare/0000000...1234567","commits":[{"id":"1234567890abcdef1234567890abcdef12345678","message":"Fix the login redirect","timestamp":"2024-10-27T12:00:00Z","url":"https://github.com/octocat/hello-world/commit/1234567890abcdef1234567890abcdef12345678","author":{"name":"The Octocat","email":"octocat@github.com","username":"octocat"},"added":[],"removed":[],"modified":["app/Http/Controllers/AuthController.php"]}],"head_commit":{"id":"1234567890abcdef1234567890abcdef12345678","message":"Fix the login redirect"},"repository":{"id":1296269,"name":"hello-world","full_name":"octocat/hello-world","private":false,"default_branch":"main","html_url":"https://github.com/octocat/hello-world"},"pusher":{"name":"octocat","email":"octocat@github.com"},"sender":{"login":"octocat","id":1,"type":"User"}}"#;
const GITHUB_PULL_REQUEST: &str = r#"{"action":"opened","number":42,"pull_request":{"id":1,"number":42,"state":"open","title":"Add dark mode","body":"Adds a dark theme toggle.","draft":false,"merged":false,"html_url":"https://github.com/octocat/hello-world/pull/42","user":{"login":"octocat","id":1},"head":{"ref":"dark-mode","sha":"abcdef1234567890abcdef1234567890abcdef12"},"base":{"ref":"main","sha":"1234567890abcdef1234567890abcdef12345678"},"additions":24,"deletions":3,"changed_files":2},"repository":{"id":1296269,"name":"hello-world","full_name":"octocat/hello-world","private":false,"html_url":"https://github.com/octocat/hello-world"},"sender":{"login":"octocat","id":1,"type":"User"}}"#;
const GITHUB_ISSUES: &str = r#"{"action":"opened","issue":{"id":1,"number":7,"state":"open","title":"Checkout button does nothing on Safari","body":"Steps to reproduce: click Pay.","labels":[{"id":1,"name":"bug","color":"d73a4a"}],"user":{"login":"octocat","id":1},"html_url":"https://github.com/octocat/hello-world/issues/7"},"repository":{"id":1296269,"name":"hello-world","full_name":"octocat/hello-world","private":false,"html_url":"https://github.com/octocat/hello-world"},"sender":{"login":"octocat","id":1,"type":"User"}}"#;

const SHOPIFY_ORDERS_CREATE: &str = r##"{"id":820982911946154500,"admin_graphql_api_id":"gid://shopify/Order/820982911946154500","name":"#1001","order_number":1001,"email":"jenny@example.com","created_at":"2024-10-27T12:00:00-04:00","currency":"USD","financial_status":"paid","fulfillment_status":null,"total_price":"49.00","subtotal_price":"45.00","total_tax":"4.00","customer":{"id":115310627314723950,"email":"jenny@example.com","first_name":"Jenny","last_name":"Rosen"},"line_items":[{"id":866550311766439000,"title":"Sample T-Shirt","variant_id":808950810,"sku":"TSHIRT-M","quantity":1,"price":"45.00"}],"shipping_address":{"first_name":"Jenny","last_name":"Rosen","address1":"123 Main St","city":"Ottawa","province_code":"ON","country_code":"CA","zip":"K1P 1J1"}}"##;
const SHOPIFY_PRODUCTS_UPDATE: &str = r#"{"id":632910392,"admin_graphql_api_id":"gid://shopify/Product/632910392","title":"Sample T-Shirt","vendor":"Paddock Test","product_type":"Apparel","handle":"sample-t-shirt","status":"active","updated_at":"2024-10-27T12:00:00-04:00","tags":"summer, cotton","variants":[{"id":808950810,"product_id":632910392,"title":"Medium","sku":"TSHIRT-M","price":"45.00","inventory_quantity":12}],"options":[{"id":594680422,"name":"Size","values":["Small","Medium","Large"]}]}"#;

pub const CATALOG: &[Sample] = &[
    Sample {
        provider: "stripe",
        event: "payment_intent.succeeded",
        body: STRIPE_PAYMENT_INTENT_SUCCEEDED,
    },
    Sample {
        provider: "stripe",
        event: "charge.refunded",
        body: STRIPE_CHARGE_REFUNDED,
    },
    Sample {
        provider: "stripe",
        event: "checkout.session.completed",
        body: STRIPE_CHECKOUT_COMPLETED,
    },
    Sample {
        provider: "stripe",
        event: "invoice.paid",
        body: STRIPE_INVOICE_PAID,
    },
    Sample {
        provider: "stripe",
        event: "customer.subscription.updated",
        body: STRIPE_SUBSCRIPTION_UPDATED,
    },
    Sample {
        provider: "github",
        event: "push",
        body: GITHUB_PUSH,
    },
    Sample {
        provider: "github",
        event: "pull_request",
        body: GITHUB_PULL_REQUEST,
    },
    Sample {
        provider: "github",
        event: "issues",
        body: GITHUB_ISSUES,
    },
    Sample {
        provider: "shopify",
        event: "orders/create",
        body: SHOPIFY_ORDERS_CREATE,
    },
    Sample {
        provider: "shopify",
        event: "products/update",
        body: SHOPIFY_PRODUCTS_UPDATE,
    },
];

/// `[{provider, event}]` for the page's picker.
pub fn list() -> Value {
    CATALOG
        .iter()
        .map(|s| json!({"provider": s.provider, "event": s.event}))
        .collect()
}

/// `X-Shopify-Hmac-Sha256`: base64 of HMAC-SHA256(body).
fn sign_shopify(secret: &[u8], body: &[u8]) -> String {
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, secret);
    base64::engine::general_purpose::STANDARD.encode(ring::hmac::sign(&key, body).as_ref())
}

/// Headers and body for one sample delivery. `secret` empty = unsigned.
/// `uniq` makes each delivery's ids distinct; `now` is the Stripe signature time.
pub fn build(
    provider: &str,
    event: &str,
    secret: &str,
    uniq: u64,
    now: u64,
) -> Option<(Vec<(String, String)>, Vec<u8>)> {
    let s = CATALOG
        .iter()
        .find(|s| s.provider.eq_ignore_ascii_case(provider) && s.event == event)?;
    let body = s
        .body
        .replace("__ID__", &format!("{uniq:016x}"))
        .into_bytes();
    let h = |k: &str, v: &str| (k.to_string(), v.to_string());
    let mut headers = vec![h("content-type", "application/json")];
    let sig = secret.as_bytes();
    let guid = format!("{uniq:016x}-0000-4000-8000-000000000000");
    match s.provider {
        "stripe" => {
            headers.push(h(
                "user-agent",
                "Stripe/1.0 (+https://stripe.com/docs/webhooks)",
            ));
            if !sig.is_empty() {
                headers.push(h(
                    "stripe-signature",
                    &crate::webhooks::sign_stripe(sig, &body, now),
                ));
            }
        }
        "github" => {
            headers.push(h("user-agent", "GitHub-Hookshot/paddock"));
            headers.push(h("x-github-event", s.event));
            headers.push(h("x-github-delivery", &guid));
            if !sig.is_empty() {
                headers.push(h(
                    "x-hub-signature-256",
                    &crate::webhooks::sign_github(sig, &body),
                ));
            }
        }
        _ => {
            headers.push(h("user-agent", "Shopify-Captain-Hook"));
            headers.push(h("x-shopify-topic", s.event));
            headers.push(h("x-shopify-shop-domain", "paddock-test.myshopify.com"));
            headers.push(h("x-shopify-webhook-id", &guid));
            if !sig.is_empty() {
                headers.push(h("x-shopify-hmac-sha256", &sign_shopify(sig, &body)));
            }
        }
    }
    Some((headers, body))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::webhooks::{verify_github, verify_stripe, Verdict};

    fn hdr<'a>(h: &'a [(String, String)], n: &str) -> &'a str {
        h.iter()
            .find(|(k, _)| k == n)
            .map(|(_, v)| v.as_str())
            .unwrap_or("")
    }

    #[test]
    fn every_payload_is_json_with_its_provider_keys() {
        assert_eq!(CATALOG.len(), 10);
        for s in CATALOG {
            let (_, body) = build(s.provider, s.event, "", 7, 0).unwrap();
            assert!(!String::from_utf8_lossy(&body).contains("__ID__"));
            let v: Value = serde_json::from_slice(&body)
                .unwrap_or_else(|e| panic!("{} {}: {e}", s.provider, s.event));
            let keys: &[&str] = match (s.provider, s.event) {
                ("stripe", _) => &["id", "object", "type", "data"],
                ("github", "push") => &["ref", "commits", "repository"],
                ("github", _) => &["action", "repository", "sender"],
                ("shopify", "orders/create") => &["id", "line_items", "customer"],
                _ => &["id", "title", "variants"],
            };
            for k in keys {
                assert!(v.get(k).is_some(), "{} {} lacks `{k}`", s.provider, s.event);
            }
            if s.provider == "stripe" {
                assert_eq!(v["type"], s.event);
                assert!(v["data"]["object"].is_object());
            }
        }
        let pr: Value =
            serde_json::from_slice(&build("github", "pull_request", "", 1, 0).unwrap().1).unwrap();
        assert_eq!(pr["action"], "opened");
        assert!(
            build("stripe", "nope", "", 1, 0).is_none()
                && build("paypal", "push", "", 1, 0).is_none()
        );
    }

    #[test]
    fn stripe_and_github_signatures_pass_the_existing_verifier() {
        let (h, b) = build("stripe", "invoice.paid", "whsec_x", 1, 1_730_000_000).unwrap();
        assert_eq!(
            verify_stripe(b"whsec_x", &b, hdr(&h, "stripe-signature"), 1_730_000_000),
            Verdict::Valid
        );
        assert!(matches!(
            verify_stripe(b"other", &b, hdr(&h, "stripe-signature"), 1_730_000_000),
            Verdict::Invalid(_)
        ));
        let (h, b) = build("GitHub", "push", "s3cret", 1, 0).unwrap();
        assert_eq!(
            verify_github(b"s3cret", &b, hdr(&h, "x-hub-signature-256")),
            Verdict::Valid
        );
        assert_eq!(hdr(&h, "x-github-event"), "push");
    }

    #[test]
    fn shopify_signature_is_base64_hmac_and_no_secret_means_unsigned() {
        let (h, b) = build("shopify", "orders/create", "shh", 1, 0).unwrap();
        let sig = base64::engine::general_purpose::STANDARD
            .decode(hdr(&h, "x-shopify-hmac-sha256"))
            .unwrap();
        assert!(ring::hmac::verify(
            &ring::hmac::Key::new(ring::hmac::HMAC_SHA256, b"shh"),
            &b,
            &sig
        )
        .is_ok());
        assert_eq!(hdr(&h, "x-shopify-topic"), "orders/create");
        for (p, e) in [
            ("stripe", "invoice.paid"),
            ("github", "push"),
            ("shopify", "orders/create"),
        ] {
            let (h, _) = build(p, e, "", 1, 0).unwrap();
            assert!(!h
                .iter()
                .any(|(k, _)| k.contains("signature") || k.contains("hmac")));
        }
    }
}
