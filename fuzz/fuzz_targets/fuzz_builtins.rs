// Author: spicyzhug@gmail.com
// Copyright: lituus-io, all rights reserved

//! Fuzz target: Builtin function evaluation with structured input
//!
//! Uses `arbitrary` to generate structured inputs (not just random bytes)
//! that target specific builtin functions.
//!
//! Security targets:
//! - f64 → usize overflow in fn::select, fn::substring, fn::randomString
//! - OOM in fn::randomString with huge length
//! - Panics in fn::split, fn::join, fn::toJSON, fn::toBase64
//! - Secret value handling (fn::secret wrapping)
//! - Secret taint: whatever a builtin computes from a secret is a secret

#![no_main]
use arbitrary::Arbitrary;
use libfuzzer_sys::fuzz_target;
use std::borrow::Cow;

use pulumi_rs_yaml_core::diag::Diagnostics;
use pulumi_rs_yaml_core::eval::builtins;
use pulumi_rs_yaml_core::eval::value::Value;

/// Structured input that maps to evaluator Value types.
#[derive(Debug, Arbitrary)]
enum FuzzValue {
    Null,
    Bool(bool),
    Number(f64),
    Str(String),
    List(Vec<FuzzValue>),
}

impl FuzzValue {
    fn to_value(&self) -> Value<'static> {
        match self {
            FuzzValue::Null => Value::Null,
            FuzzValue::Bool(b) => Value::Bool(*b),
            FuzzValue::Number(n) => Value::Number(*n),
            FuzzValue::Str(s) => Value::String(Cow::Owned(s.clone())),
            FuzzValue::List(items) => {
                // Limit list depth/size to prevent trivial OOM
                let items: Vec<_> = items.iter().take(100).map(|v| v.to_value()).collect();
                Value::List(items)
            }
        }
    }
}

#[derive(Debug, Arbitrary)]
struct FuzzInput {
    value: FuzzValue,
    index: FuzzValue,
    separator: String,
}

fuzz_target!(|input: FuzzInput| {
    let value = input.value.to_value();
    let index = input.index.to_value();

    // fn::toJSON — must never panic
    {
        let mut diags = Diagnostics::new();
        let _ = builtins::eval_to_json(&value, &mut diags);
    }

    // fn::secret — must never panic
    {
        let result = builtins::eval_secret(value.clone());
        // Display must mask the secret
        let display = format!("{}", result);
        assert_eq!(display, "[secret]", "secret must be masked in Display");
    }

    // fn::select — must never panic, even with extreme f64 values
    {
        let mut diags = Diagnostics::new();
        let _ = builtins::eval_select(&index, &value, &mut diags);
    }

    // fn::split — must never panic
    {
        let sep = Value::String(Cow::Owned(input.separator.clone()));
        let mut diags = Diagnostics::new();
        let _ = builtins::eval_split(&sep, &value, &mut diags);
    }

    // fn::join — must never panic
    {
        let sep = Value::String(Cow::Owned(input.separator.clone()));
        let mut diags = Diagnostics::new();
        let _ = builtins::eval_join(&sep, &value, &mut diags);
    }

    // fn::randomString — test with CAPPED length to avoid OOM
    // (testing the code path, not allocating terabytes)
    {
        let capped = match &value {
            Value::Number(n) if *n >= 0.0 && *n <= 1024.0 => Value::Number(*n),
            Value::Number(_) => Value::Number(10.0), // replace dangerous values
            other => other.clone(),
        };
        let mut diags = Diagnostics::new();
        let _ = builtins::eval_random_string(&capped, &mut diags);
    }

    // fn::toBase64 / fn::fromBase64 — must never panic
    {
        let mut diags = Diagnostics::new();
        let _ = builtins::eval_to_base64(&value, &mut diags);
    }
    {
        let mut diags = Diagnostics::new();
        let _ = builtins::eval_from_base64(&value, &mut diags);
    }

    // A secret stays a secret through what is computed from it. `fn::toJSON`
    // once wrote a secret's plain value into a plain string, and the string
    // builtins refused a secret as "not a string".
    {
        let whole = builtins::eval_secret(value.clone());
        // The secret one level down: the first element of a list.
        let inside = match &value {
            Value::List(items) if !items.is_empty() => {
                let mut items = items.clone();
                items[0] = builtins::eval_secret(items[0].clone());
                Value::List(items)
            }
            _ => whole.clone(),
        };
        let sep = Value::String(Cow::Owned(input.separator.clone()));
        let mut diags = Diagnostics::new();
        let computed = [
            builtins::eval_to_json(&whole, &mut diags),
            builtins::eval_to_json(&inside, &mut diags),
            builtins::eval_join(&sep, &inside, &mut diags),
            builtins::eval_join(&builtins::eval_secret(sep.clone()), &value, &mut diags),
            builtins::eval_split(&sep, &whole, &mut diags),
            builtins::eval_select(&index, &whole, &mut diags),
            builtins::eval_select(&builtins::eval_secret(index.clone()), &value, &mut diags),
            builtins::eval_to_base64(&whole, &mut diags),
            builtins::eval_from_base64(&whole, &mut diags),
        ];
        for (i, result) in computed.iter().enumerate() {
            if let Some(result) = result {
                assert!(
                    matches!(result, Value::Secret(inner) if !inner.is_secret()),
                    "builtin {i} lost a secret, or wrapped one twice: {result:?}"
                );
            }
        }
        // And the plain value computes what it always did: the secret
        // answer is the plain answer, wrapped.
        let mut plain_diags = Diagnostics::new();
        let plain = builtins::eval_to_json(&value, &mut plain_diags);
        assert_eq!(
            computed[0].as_ref().map(|v| v.unwrap_secret().clone()),
            plain,
            "fn::toJSON of a secret is the JSON of its value"
        );
    }

    // v0.4.0: math builtins — must never panic
    {
        let mut diags = Diagnostics::new();
        let _ = builtins::eval_abs(&value, &mut diags);
    }
    {
        let mut diags = Diagnostics::new();
        let _ = builtins::eval_floor(&value, &mut diags);
    }
    {
        let mut diags = Diagnostics::new();
        let _ = builtins::eval_ceil(&value, &mut diags);
    }
    {
        let mut diags = Diagnostics::new();
        let _ = builtins::eval_max(&value, &mut diags);
    }
    {
        let mut diags = Diagnostics::new();
        let _ = builtins::eval_min(&value, &mut diags);
    }

    // v0.4.0: string builtins — must never panic
    {
        let mut diags = Diagnostics::new();
        let _ = builtins::eval_string_len(&value, &mut diags);
    }
    {
        let mut diags = Diagnostics::new();
        let _ = builtins::eval_substring(&value, &index, &value, &mut diags);
    }

    // v0.4.0: Value::from_json_owned — must never panic
    {
        let json_val = value.to_json();
        let _ = Value::from_json_owned(json_val);
    }
});
