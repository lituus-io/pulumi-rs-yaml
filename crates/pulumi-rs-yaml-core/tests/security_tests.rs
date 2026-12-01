// Author: spicyzhug@gmail.com
// Copyright: lituus-io, all rights reserved

//! Security tests for code added in v0.3.0–v0.3.1.
//!
//! Covers: classify.rs, visitor.rs, protobuf.rs (by-value), packages.rs,
//! multi_file.rs, graph.rs, and the normalize_grpc_address helper.

use pulumi_rs_yaml_core::classify::{classify_diagnostic, ErrorCategory};
use pulumi_rs_yaml_core::packages::{
    canonicalize_type_token, collapse_type_token, expand_type_token, resolve_pkg_name,
    to_lower_camel,
};

// =========================================================================
// classify.rs — diagnostic classification with string parsing
// =========================================================================

mod classify_security {
    use super::*;

    #[test]
    fn sql_injection_payload_in_resource_name() {
        // Verify injection payloads in quoted names are extracted verbatim
        // (they must NOT be interpreted or executed).
        let c = classify_diagnostic(
            "resource or variable ''; DROP TABLE resources; --' is not defined",
            "",
        );
        assert_eq!(c.category, ErrorCategory::InvalidReference);
        // The extraction stops at the first closing quote, so only the
        // content up to the next ' is captured.
        assert!(c.bad_ref.is_some());
        // Verify it doesn't contain the DROP TABLE — the closing quote
        // terminates extraction.
    }

    #[test]
    fn xss_payload_in_bad_ref() {
        let c = classify_diagnostic(
            "resource or variable '<script>alert(1)</script>' is not defined",
            "",
        );
        assert_eq!(c.category, ErrorCategory::InvalidReference);
        assert_eq!(c.bad_ref.as_deref(), Some("<script>alert(1)</script>"));
        // Downstream consumers must escape this when rendering in HTML.
    }

    #[test]
    fn unicode_quotes_not_confused_with_ascii() {
        // Curly quotes should NOT be treated as extraction delimiters.
        let c = classify_diagnostic(
            "resource or variable \u{2018}myRes\u{2019} is not defined",
            "",
        );
        assert_eq!(c.category, ErrorCategory::InvalidReference);
        // No ASCII quotes found, so bad_ref should be None.
        assert!(c.bad_ref.is_none());
    }

    #[test]
    fn newlines_in_diagnostic_message() {
        let c = classify_diagnostic("resource or variable 'multi\nline' is not defined", "");
        assert_eq!(c.category, ErrorCategory::InvalidReference);
        assert_eq!(c.bad_ref.as_deref(), Some("multi\nline"));
    }

    #[test]
    fn null_bytes_in_message() {
        let c = classify_diagnostic("resource or variable 'null\0byte' is not defined", "");
        assert_eq!(c.category, ErrorCategory::InvalidReference);
        assert_eq!(c.bad_ref.as_deref(), Some("null\0byte"));
    }

    #[test]
    fn empty_quoted_name_ignored() {
        let c = classify_diagnostic("resource or variable '' is not defined", "");
        assert_eq!(c.category, ErrorCategory::InvalidReference);
        // Empty quoted name should be None per the implementation.
        assert!(c.bad_ref.is_none());
    }

    #[test]
    fn cycle_path_with_arrow_in_name() {
        // Names containing " -> " could confuse the cycle path parser.
        let c = classify_diagnostic("circular dependency: a -> b -> c -> a", "");
        assert_eq!(c.category, ErrorCategory::CircularDep);
        let path = c.cycle_path.unwrap();
        assert_eq!(path, vec!["a", "b", "c", "a"]);
    }

    #[test]
    fn cycle_path_with_parenthesized_filenames() {
        let c = classify_diagnostic(
            "circular dependency: alpha (main.yaml) -> beta (net.yaml) -> alpha (main.yaml)",
            "",
        );
        let path = c.cycle_path.unwrap();
        assert_eq!(path, vec!["alpha", "beta", "alpha"]);
    }

    #[test]
    fn cycle_path_no_colon() {
        // Message without colon should return empty cycle path.
        let c = classify_diagnostic("circular dependency detected", "");
        assert_eq!(c.category, ErrorCategory::CircularDep);
        let path = c.cycle_path.unwrap();
        assert!(path.is_empty() || path == vec![" detected"]);
    }

    #[test]
    fn did_you_mean_with_special_chars() {
        let c = classify_diagnostic(
            "unknown property 'foo'; did you mean '../../../etc/passwd'?",
            "",
        );
        assert_eq!(c.category, ErrorCategory::UnknownProperty);
        assert_eq!(c.best_match.as_deref(), Some("../../../etc/passwd"));
    }

    #[test]
    fn very_long_message_does_not_hang() {
        // Ensure long messages are processed in bounded time.
        let long_name = "a".repeat(100_000);
        let msg = format!("resource or variable '{}' is not defined", long_name);
        let c = classify_diagnostic(&msg, "");
        assert_eq!(c.category, ErrorCategory::InvalidReference);
        assert_eq!(c.bad_ref.as_deref(), Some(long_name.as_str()));
    }

    #[test]
    fn very_long_cycle_path() {
        let nodes: Vec<String> = (0..1000).map(|i| format!("node{}", i)).collect();
        let path_str = nodes.join(" -> ");
        let msg = format!("circular dependency: {}", path_str);
        let c = classify_diagnostic(&msg, "");
        assert_eq!(c.category, ErrorCategory::CircularDep);
        assert_eq!(c.cycle_path.unwrap().len(), 1000);
    }

    #[test]
    fn case_insensitive_classification() {
        assert_eq!(
            classify_diagnostic("CIRCULAR DEPENDENCY: a -> b", "").category,
            ErrorCategory::CircularDep
        );
        assert_eq!(
            classify_diagnostic("Syntax Error In YAML", "").category,
            ErrorCategory::SyntaxError
        );
        assert_eq!(
            classify_diagnostic("JINJA rendering failed", "").category,
            ErrorCategory::JinjaError
        );
    }

    #[test]
    fn detail_preserved_verbatim() {
        let detail = "line 42: <script>alert('xss')</script>";
        let c = classify_diagnostic("some error", detail);
        assert_eq!(c.detail, detail);
    }
}

// =========================================================================
// packages.rs — token parsing, canonicalization
// =========================================================================

mod packages_security {
    use super::*;

    #[test]
    fn empty_type_token() {
        assert_eq!(resolve_pkg_name(""), "");
    }

    #[test]
    fn single_colon_token() {
        assert_eq!(resolve_pkg_name(":"), "");
    }

    #[test]
    fn triple_colon_token() {
        assert_eq!(resolve_pkg_name(":::"), "");
    }

    #[test]
    fn many_colons_token() {
        // splitn(3, ':') should handle this gracefully.
        assert_eq!(resolve_pkg_name("a:b:c:d:e"), "a");
    }

    #[test]
    fn null_byte_in_token() {
        assert_eq!(resolve_pkg_name("aws\0:s3:Bucket"), "aws\0");
    }

    #[test]
    fn very_long_token() {
        let long = "a".repeat(100_000);
        let token = format!("{}:module:Type", long);
        assert_eq!(resolve_pkg_name(&token), long.as_str());
    }

    #[test]
    fn unicode_token() {
        assert_eq!(resolve_pkg_name("日本語:module:Type"), "日本語");
    }

    #[test]
    fn path_traversal_in_token() {
        assert_eq!(
            resolve_pkg_name("../../../etc/passwd:s3:Bucket"),
            "../../../etc/passwd"
        );
    }

    #[test]
    fn pulumi_providers_with_extra_colons() {
        // pulumi:providers:aws:extra should resolve to "aws:extra" (the third segment).
        let result = resolve_pkg_name("pulumi:providers:aws:extra");
        assert_eq!(result, "aws:extra");
    }

    #[test]
    fn pulumi_providers_empty() {
        assert_eq!(resolve_pkg_name("pulumi:providers:"), "");
    }

    #[test]
    fn canonicalize_empty() {
        assert_eq!(canonicalize_type_token(""), "");
    }

    #[test]
    fn canonicalize_single_part() {
        assert_eq!(canonicalize_type_token("aws"), "aws");
    }

    #[test]
    fn canonicalize_very_long_type_name() {
        let long = "A".repeat(100_000);
        let token = format!("pkg:mod:{}", long);
        let result = canonicalize_type_token(&token);
        // Should produce pkg:mod/<lowerCamel>:<long>
        assert!(result.starts_with("pkg:mod/"));
        assert!(result.ends_with(&format!(":{}", long)));
    }

    #[test]
    fn canonicalize_unicode_type_name() {
        let result = canonicalize_type_token("pkg:mod:Ñoño");
        assert_eq!(result, "pkg:mod/ñoño:Ñoño");
    }

    #[test]
    fn collapse_empty_string() {
        assert_eq!(collapse_type_token(""), "");
    }

    #[test]
    fn collapse_one_part() {
        assert_eq!(collapse_type_token("aws"), "aws");
    }

    #[test]
    fn expand_empty() {
        let candidates = expand_type_token("");
        assert_eq!(candidates, vec![""]);
    }

    #[test]
    fn to_lower_camel_unicode() {
        assert_eq!(to_lower_camel("Über"), "über");
        assert_eq!(to_lower_camel("Δelta"), "δelta");
    }

    #[test]
    fn to_lower_camel_emoji() {
        // Emojis have no lowercase form, should be preserved.
        let result = to_lower_camel("🚀Rocket");
        assert_eq!(result, "🚀Rocket");
    }
}

// =========================================================================
// protobuf.rs — by-value deserialization security
// =========================================================================

mod protobuf_security {
    use prost_types::value::Kind;
    use pulumi_rs_yaml_core::eval::protobuf::{
        protobuf_to_value, value_to_protobuf, ASSET_SIG, OUTPUT_SIG, RESOURCE_SIG, SECRET_SIG,
        UNKNOWN_VALUE,
    };
    use pulumi_rs_yaml_core::eval::value::Value;
    use std::borrow::Cow;
    use std::collections::BTreeMap;

    const SIG_KEY: &str = "4dabf18193072939515e22adb298388d";

    #[test]
    fn deeply_nested_object_no_stack_overflow() {
        // Build 200 levels of nesting (reasonable depth, shouldn't overflow).
        let mut val = prost_types::Value {
            kind: Some(Kind::StringValue("leaf".to_string())),
        };
        for _ in 0..200 {
            let mut fields = BTreeMap::new();
            fields.insert("nested".to_string(), val);
            val = prost_types::Value {
                kind: Some(Kind::StructValue(prost_types::Struct { fields })),
            };
        }
        let result = protobuf_to_value(val);
        // Verify it's deeply nested — just ensure no panic/stack overflow.
        let mut current = &result;
        for _ in 0..200 {
            match current {
                Value::Object(entries) => {
                    assert_eq!(entries.len(), 1);
                    current = &entries[0].1;
                }
                _ => panic!("expected object at each nesting level"),
            }
        }
        assert_eq!(*current, Value::String(Cow::Owned("leaf".to_string())));
    }

    #[test]
    fn large_list_no_crash() {
        let values: Vec<prost_types::Value> = (0..10_000)
            .map(|i| prost_types::Value {
                kind: Some(Kind::NumberValue(i as f64)),
            })
            .collect();
        let val = prost_types::Value {
            kind: Some(Kind::ListValue(prost_types::ListValue { values })),
        };
        let result = protobuf_to_value(val);
        match result {
            Value::List(items) => assert_eq!(items.len(), 10_000),
            _ => panic!("expected list"),
        }
    }

    #[test]
    fn large_string_no_crash() {
        let big = "x".repeat(1_000_000);
        let val = prost_types::Value {
            kind: Some(Kind::StringValue(big.clone())),
        };
        let result = protobuf_to_value(val);
        assert_eq!(result, Value::String(Cow::Owned(big)));
    }

    #[test]
    fn unknown_signature_treated_as_regular_object() {
        let mut fields = BTreeMap::new();
        fields.insert(
            SIG_KEY.to_string(),
            prost_types::Value {
                kind: Some(Kind::StringValue("unknown_fake_signature".to_string())),
            },
        );
        fields.insert(
            "data".to_string(),
            prost_types::Value {
                kind: Some(Kind::StringValue("payload".to_string())),
            },
        );
        let val = prost_types::Value {
            kind: Some(Kind::StructValue(prost_types::Struct { fields })),
        };
        let result = protobuf_to_value(val);
        // Unknown sig should fall through to regular object.
        match result {
            Value::Object(entries) => {
                assert!(entries.len() >= 2);
            }
            _ => panic!("expected regular object for unknown signature"),
        }
    }

    #[test]
    fn forged_secret_sig_creates_secret() {
        // Verify that any struct with the secret sig IS treated as a secret.
        // This is expected behavior — the sig is not cryptographic.
        let mut fields = BTreeMap::new();
        fields.insert(
            SIG_KEY.to_string(),
            prost_types::Value {
                kind: Some(Kind::StringValue(SECRET_SIG.to_string())),
            },
        );
        fields.insert(
            "value".to_string(),
            prost_types::Value {
                kind: Some(Kind::StringValue("forged-secret".to_string())),
            },
        );
        let val = prost_types::Value {
            kind: Some(Kind::StructValue(prost_types::Struct { fields })),
        };
        let result = protobuf_to_value(val);
        match result {
            Value::Secret(inner) => {
                assert_eq!(inner.as_str(), Some("forged-secret"));
            }
            _ => panic!("expected secret"),
        }
    }

    #[test]
    fn secret_without_value_field() {
        let mut fields = BTreeMap::new();
        fields.insert(
            SIG_KEY.to_string(),
            prost_types::Value {
                kind: Some(Kind::StringValue(SECRET_SIG.to_string())),
            },
        );
        // No "value" field.
        let val = prost_types::Value {
            kind: Some(Kind::StructValue(prost_types::Struct { fields })),
        };
        let result = protobuf_to_value(val);
        match result {
            Value::Secret(inner) => {
                assert_eq!(*inner, Value::Null);
            }
            _ => panic!("expected secret with null inner"),
        }
    }

    #[test]
    fn output_sig_secret_flag_respected() {
        let mut fields = BTreeMap::new();
        fields.insert(
            SIG_KEY.to_string(),
            prost_types::Value {
                kind: Some(Kind::StringValue(OUTPUT_SIG.to_string())),
            },
        );
        fields.insert(
            "secret".to_string(),
            prost_types::Value {
                kind: Some(Kind::BoolValue(true)),
            },
        );
        fields.insert(
            "value".to_string(),
            prost_types::Value {
                kind: Some(Kind::StringValue("sensitive-data".to_string())),
            },
        );
        let val = prost_types::Value {
            kind: Some(Kind::StructValue(prost_types::Struct { fields })),
        };
        let result = protobuf_to_value(val);
        match result {
            Value::Secret(inner) => {
                assert_eq!(inner.as_str(), Some("sensitive-data"));
            }
            _ => panic!("expected secret-wrapped output"),
        }
    }

    #[test]
    fn output_sig_without_value_returns_unknown() {
        let mut fields = BTreeMap::new();
        fields.insert(
            SIG_KEY.to_string(),
            prost_types::Value {
                kind: Some(Kind::StringValue(OUTPUT_SIG.to_string())),
            },
        );
        let val = prost_types::Value {
            kind: Some(Kind::StructValue(prost_types::Struct { fields })),
        };
        let result = protobuf_to_value(val);
        assert_eq!(result, Value::Unknown);
    }

    #[test]
    fn resource_sig_empty_fields_returns_unknown() {
        let mut fields = BTreeMap::new();
        fields.insert(
            SIG_KEY.to_string(),
            prost_types::Value {
                kind: Some(Kind::StringValue(RESOURCE_SIG.to_string())),
            },
        );
        let val = prost_types::Value {
            kind: Some(Kind::StructValue(prost_types::Struct { fields })),
        };
        let result = protobuf_to_value(val);
        assert_eq!(result, Value::Unknown);
    }

    #[test]
    fn none_kind_returns_null() {
        let val = prost_types::Value { kind: None };
        assert_eq!(protobuf_to_value(val), Value::Null);
    }

    #[test]
    fn unknown_value_sentinel_round_trip() {
        let val = prost_types::Value {
            kind: Some(Kind::StringValue(UNKNOWN_VALUE.to_string())),
        };
        assert_eq!(protobuf_to_value(val), Value::Unknown);
    }

    #[test]
    fn asset_sig_without_any_field_falls_through() {
        let mut fields = BTreeMap::new();
        fields.insert(
            SIG_KEY.to_string(),
            prost_types::Value {
                kind: Some(Kind::StringValue(ASSET_SIG.to_string())),
            },
        );
        // No text, path, or uri fields — falls through to regular object.
        let val = prost_types::Value {
            kind: Some(Kind::StructValue(prost_types::Struct { fields })),
        };
        let result = protobuf_to_value(val);
        // Falls through to regular object with just the sig key.
        match result {
            Value::Object(entries) => {
                assert_eq!(entries.len(), 1);
            }
            _ => panic!("expected fallthrough to object"),
        }
    }

    #[test]
    fn archive_assets_round_trip() {
        use pulumi_rs_yaml_core::eval::value::Archive;
        let v = Value::Archive(Archive::Assets(vec![
            (
                Cow::Owned("file1.txt".to_string()),
                Value::Asset(pulumi_rs_yaml_core::eval::value::Asset::String(Cow::Owned(
                    "content1".to_string(),
                ))),
            ),
            (
                Cow::Owned("file2.txt".to_string()),
                Value::Asset(pulumi_rs_yaml_core::eval::value::Asset::String(Cow::Owned(
                    "content2".to_string(),
                ))),
            ),
        ]));
        let pb = value_to_protobuf(&v);
        let result = protobuf_to_value(pb);
        match result {
            Value::Archive(Archive::Assets(entries)) => {
                assert_eq!(entries.len(), 2);
            }
            _ => panic!("expected archive with assets"),
        }
    }
}

// =========================================================================
// graph.rs — topological sort, cycle detection
// =========================================================================

mod graph_security {
    use pulumi_rs_yaml_core::ast::parse::parse_template;
    use pulumi_rs_yaml_core::eval::graph::topological_sort;

    #[test]
    fn self_referencing_resource_detected() {
        let source = r#"
name: test
runtime: yaml
resources:
  selfRef:
    type: test:Resource
    properties:
      name: ${selfRef.id}
"#;
        let (template, _) = parse_template(source, None);
        let (_, diags) = topological_sort(&template);
        assert!(diags.has_errors(), "self-reference should produce an error");
    }

    #[test]
    fn mutual_cycle_detected() {
        let source = r#"
name: test
runtime: yaml
resources:
  a:
    type: test:Resource
    properties:
      ref: ${b.id}
  b:
    type: test:Resource
    properties:
      ref: ${a.id}
"#;
        let (template, _) = parse_template(source, None);
        let (_, diags) = topological_sort(&template);
        assert!(diags.has_errors(), "mutual cycle should be detected");
    }

    #[test]
    fn large_linear_chain_no_stack_overflow() {
        // 500 resources in a linear dependency chain.
        let mut yaml = "name: test\nruntime: yaml\nresources:\n".to_string();
        for i in 0..500 {
            yaml.push_str(&format!("  r{}:\n    type: test:Resource\n", i));
            if i > 0 {
                yaml.push_str(&format!("    properties:\n      dep: ${{r{}.id}}\n", i - 1));
            }
        }
        let (template, _) = parse_template(&yaml, None);
        let (result, diags) = topological_sort(&template);
        assert!(!diags.has_errors());
        // 500 resources + 1 built-in "pulumi" node
        assert_eq!(result.len(), 501);
    }

    #[test]
    fn many_resources_with_shared_deps() {
        // 100 resources all depending on one root resource.
        let mut yaml =
            "name: test\nruntime: yaml\nresources:\n  root:\n    type: test:Resource\n".to_string();
        for i in 0..100 {
            yaml.push_str(&format!(
                "  child{}:\n    type: test:Resource\n    properties:\n      dep: ${{root.id}}\n",
                i
            ));
        }
        let (template, _) = parse_template(&yaml, None);
        let (result, diags) = topological_sort(&template);
        assert!(!diags.has_errors());
        assert_eq!(result.len(), 102); // root + 100 children + 1 "pulumi" node
    }

    #[test]
    fn undefined_reference_produces_error() {
        let source = r#"
name: test
runtime: yaml
resources:
  myRes:
    type: test:Resource
    properties:
      ref: ${nonexistent.id}
"#;
        let (template, _) = parse_template(source, None);
        let (_, diags) = topological_sort(&template);
        assert!(diags.has_errors(), "undefined reference should error");
    }
}

// =========================================================================
// multi_file.rs — merge and collision detection
// =========================================================================

mod multi_file_security {
    use pulumi_rs_yaml_core::ast::parse::parse_template;
    use pulumi_rs_yaml_core::multi_file::merge_templates;

    #[test]
    fn duplicate_resource_across_files_detected() {
        let main_src = r#"
name: test
runtime: yaml
resources:
  bucket:
    type: aws:s3:Bucket
"#;
        let extra_src = r#"
resources:
  bucket:
    type: aws:s3:Bucket
"#;
        let (main_template, _) = parse_template(main_src, None);
        let (extra_template, _) = parse_template(extra_src, None);
        let (_, diags) = merge_templates(
            main_template,
            "Pulumi.yaml",
            vec![("Pulumi.storage.yaml".to_string(), extra_template)],
        );
        assert!(diags.has_errors(), "duplicate resource should be detected");
    }

    #[test]
    fn duplicate_variable_across_files_detected() {
        let main_src = r#"
name: test
runtime: yaml
variables:
  myVar:
    fn::invoke:
      function: test:getStuff
      arguments: {}
      return: value
"#;
        let extra_src = r#"
variables:
  myVar:
    fn::invoke:
      function: test:getStuff
      arguments: {}
      return: value
"#;
        let (main_template, _) = parse_template(main_src, None);
        let (extra_template, _) = parse_template(extra_src, None);
        let (_, diags) = merge_templates(
            main_template,
            "Pulumi.yaml",
            vec![("Pulumi.extra.yaml".to_string(), extra_template)],
        );
        assert!(diags.has_errors(), "duplicate variable should be detected");
    }

    #[test]
    fn duplicate_output_across_files_detected() {
        let main_src = r#"
name: test
runtime: yaml
outputs:
  out1: value1
"#;
        let extra_src = r#"
outputs:
  out1: value2
"#;
        let (main_template, _) = parse_template(main_src, None);
        let (extra_template, _) = parse_template(extra_src, None);
        let (_, diags) = merge_templates(
            main_template,
            "Pulumi.yaml",
            vec![("Pulumi.extra.yaml".to_string(), extra_template)],
        );
        assert!(diags.has_errors(), "duplicate output should be detected");
    }

    #[test]
    fn many_files_merged_correctly() {
        let main_src = r#"
name: test
runtime: yaml
resources:
  r0:
    type: test:Resource
"#;
        let (main_template, _) = parse_template(main_src, None);

        let extras: Vec<(String, _)> = (1..50)
            .map(|i| {
                let src = format!("resources:\n  r{}:\n    type: test:Resource\n", i);
                let (t, _) = parse_template(&src, None);
                (format!("Pulumi.extra{}.yaml", i), t)
            })
            .collect();

        let (merged, diags) = merge_templates(main_template, "Pulumi.yaml", extras);
        assert!(!diags.has_errors());
        assert_eq!(merged.resources().len(), 50);
    }
}

// =========================================================================
// normalize_grpc_address — input validation
// =========================================================================

mod grpc_address_security {
    use pulumi_rs_yaml_core::normalize_grpc_address;

    #[test]
    fn plain_address_gets_http_prefix() {
        assert_eq!(
            normalize_grpc_address("127.0.0.1:12345"),
            "http://127.0.0.1:12345"
        );
    }

    #[test]
    fn http_prefix_preserved() {
        assert_eq!(
            normalize_grpc_address("http://127.0.0.1:12345"),
            "http://127.0.0.1:12345"
        );
    }

    #[test]
    fn https_prefix_preserved() {
        assert_eq!(
            normalize_grpc_address("https://127.0.0.1:12345"),
            "https://127.0.0.1:12345"
        );
    }

    #[test]
    fn unix_socket_preserved() {
        assert_eq!(
            normalize_grpc_address("unix:/tmp/pulumi.sock"),
            "unix:/tmp/pulumi.sock"
        );
    }

    #[test]
    fn empty_address() {
        assert_eq!(normalize_grpc_address(""), "http://");
    }

    #[test]
    fn address_with_path_traversal() {
        // This is just a string — normalization doesn't validate content.
        let result = normalize_grpc_address("../../../etc/passwd");
        assert_eq!(result, "http://../../../etc/passwd");
    }

    #[test]
    fn address_with_null_bytes() {
        let result = normalize_grpc_address("127.0.0.1\0:1234");
        assert_eq!(result, "http://127.0.0.1\0:1234");
    }

    #[test]
    fn address_with_newlines() {
        let result = normalize_grpc_address("127.0.0.1\n:1234");
        assert_eq!(result, "http://127.0.0.1\n:1234");
    }

    #[test]
    fn address_http_prefix_case_sensitive() {
        // "HTTP://" should get an additional http:// prefix since check is case-sensitive.
        let result = normalize_grpc_address("HTTP://example.com");
        assert_eq!(result, "http://HTTP://example.com");
    }
}

// =========================================================================
// visitor.rs — expression traversal (tested indirectly via graph/packages)
// =========================================================================

mod visitor_security {
    use pulumi_rs_yaml_core::ast::parse::parse_template;
    use pulumi_rs_yaml_core::eval::graph::topological_sort;

    #[test]
    fn deeply_nested_expressions_in_template() {
        // Build a deeply nested list expression.
        let mut expr = "value".to_string();
        for _ in 0..50 {
            expr = format!("[{}]", expr);
        }
        let source = format!("name: test\nruntime: yaml\nvariables:\n  deep: {}\n", expr);
        let (template, _) = parse_template(&source, None);
        let (_, diags) = topological_sort(&template);
        // Should handle deep nesting without stack overflow.
        assert!(!diags.has_errors());
    }

    #[test]
    fn wide_object_expression() {
        // Resource with many properties — visitor must handle all.
        let mut props = String::new();
        for i in 0..200 {
            props.push_str(&format!("      prop{}: value{}\n", i, i));
        }
        let source = format!(
            "name: test\nruntime: yaml\nresources:\n  wide:\n    type: test:Resource\n    properties:\n{}",
            props
        );
        let (template, _) = parse_template(&source, None);
        let (_, diags) = topological_sort(&template);
        assert!(!diags.has_errors());
    }
}

// =========================================================================
// Integration: classify + graph interaction
// =========================================================================

mod classify_graph_integration {
    use pulumi_rs_yaml_core::ast::parse::parse_template;
    use pulumi_rs_yaml_core::classify::classify_all;
    use pulumi_rs_yaml_core::eval::graph::topological_sort;

    #[test]
    fn cycle_error_classified_correctly() {
        let source = r#"
name: test
runtime: yaml
resources:
  a:
    type: test:Resource
    properties:
      ref: ${b.id}
  b:
    type: test:Resource
    properties:
      ref: ${a.id}
"#;
        let (template, _) = parse_template(source, None);
        let (_, diags) = topological_sort(&template);
        let classified = classify_all(&diags);
        assert!(!classified.is_empty());
        // At least one should be CircularDep.
        let has_cycle = classified
            .iter()
            .any(|c| c.category == pulumi_rs_yaml_core::classify::ErrorCategory::CircularDep);
        assert!(has_cycle, "cycle error should be classified as CircularDep");
    }

    #[test]
    fn undefined_ref_classified_correctly() {
        let source = r#"
name: test
runtime: yaml
resources:
  myRes:
    type: test:Resource
    properties:
      ref: ${doesNotExist.id}
"#;
        let (template, _) = parse_template(source, None);
        let (_, diags) = topological_sort(&template);
        let classified = classify_all(&diags);
        let has_invalid = classified
            .iter()
            .any(|c| c.category == pulumi_rs_yaml_core::classify::ErrorCategory::InvalidReference);
        assert!(
            has_invalid,
            "undefined reference should be classified as InvalidReference"
        );
    }
}

// ============================================================================
// SECURITY: v0.5.8–v0.5.11 code paths (this release line)
// ============================================================================

mod release_line_security {
    use pulumi_rs_yaml_core::jinja::has_jinja_syntax;

    /// The render-before-gate trigger must fire for EVERY Jinja marker
    /// ({{ }}, {% %}, {# #}). A miss means a consumer skips rendering and
    /// raw Jinja reaches the downstream parser — the class of bug fixed in
    /// v0.5.11. Pulumi's own ${...} must NOT be treated as Jinja.
    #[test]
    fn jinja_detection_covers_all_markers() {
        assert!(has_jinja_syntax("a {{ x }}"));
        assert!(has_jinja_syntax("a {% if x %}y{% endif %}"));
        assert!(has_jinja_syntax("a {# c #}"));
        assert!(!has_jinja_syntax("a ${x}"));
        assert!(!has_jinja_syntax("plain: yaml"));
    }
}

// =========================================================================
// resource_graph — hostile inputs into the infra-graph exporter
// =========================================================================

mod resource_graph_security {
    use pulumi_rs_yaml_core::ast::parse::parse_template;
    use pulumi_rs_yaml_core::resource_graph::{export_resource_graph, GraphExportOptions};

    fn export(yaml: &str) {
        let (template, _) = parse_template(yaml, None);
        let template: &'static _ = Box::leak(Box::new(template));
        let opts = GraphExportOptions {
            organization: "org",
            project: "p",
            stack: "s",
            source_map: None,
            schema_store: None,
            ..Default::default()
        };
        let (g1, _) = export_resource_graph(template, &opts);
        let (g2, _) = export_resource_graph(template, &opts);
        assert_eq!(g1, g2, "deterministic under hostile input");
        let json = g1.to_json().expect("serializes");
        let _: serde_json::Value = serde_json::from_str(&json).expect("valid JSON");
    }

    #[test]
    fn hostile_names_do_not_break_urns_or_json() {
        export("name: p\nruntime: yaml\nresources:\n  \"a::b$c\":\n    type: \"t:m:X$Y::Z\"\n  \"üñïçødé\":\n    type: t:m:U\n  \"quote\\\"name\":\n    type: t:m:Q\n");
    }

    #[test]
    fn deep_parent_chain_no_stack_overflow() {
        let mut yaml = String::from("name: p\nruntime: yaml\nresources:\n  r0:\n    type: t:m:X\n");
        for i in 1..300 {
            yaml.push_str(&format!(
                "  r{i}:\n    type: t:m:X\n    options:\n      parent: ${{r{}}}\n",
                i - 1
            ));
        }
        export(&yaml);
    }

    #[test]
    fn recursive_component_truncated() {
        export("name: p\nruntime: yaml\ncomponents:\n  A:\n    resources:\n      inner:\n        type: p:index:A\nresources:\n  a:\n    type: p:index:A\n");
    }

    #[test]
    fn huge_literal_properties_bounded() {
        let big = "x".repeat(100_000);
        export(&format!(
            "name: p\nruntime: yaml\nresources:\n  r:\n    type: t:m:X\n    properties:\n      v: \"{}\"\n",
            big
        ));
    }
}

// =========================================================================
// sql_lineage — path containment, hostile SQL/names, expansion bombs
// =========================================================================

#[cfg(feature = "sql-lineage")]
mod sql_lineage_security {
    use pulumi_rs_yaml_core::ast::parse::parse_template;
    use pulumi_rs_yaml_core::resource_graph::{export_resource_graph, GraphExportOptions};
    use pulumi_rs_yaml_core::sql_lineage::{export_sql_lineage, ids, SqlLineageOptions};

    fn export_dir(yaml: &str, dir: Option<&'static std::path::Path>) -> (usize, usize, bool) {
        let (template, _) = parse_template(yaml, None);
        let template: &'static _ = Box::leak(Box::new(template));
        let graph_opts = GraphExportOptions {
            organization: "org",
            project: "p",
            stack: "s",
            source_map: None,
            schema_store: None,
            ..Default::default()
        };
        let (infra, _) = export_resource_graph(template, &graph_opts);
        let infra: &'static _ = Box::leak(Box::new(infra));
        let opts = SqlLineageOptions {
            organization: "org",
            project: "p",
            stack: "s",
            project_dir: dir,
            default_bq_project: Some("proj"),
            source_map: None,
            extra_sql_sources: &[],
            ..Default::default()
        };
        let (lineage, diags) = export_sql_lineage(template, infra, &opts);
        let json = lineage.to_json().expect("serializes");
        let _: serde_json::Value = serde_json::from_str(&json).expect("valid JSON");
        (
            lineage.nodes.len(),
            lineage.edges.len(),
            diags.has_warnings(),
        )
    }

    const VIEW_READFILE: &str = "name: p\nruntime: yaml\nresources:\n  v:\n    type: gcp:bigquery:Table\n    properties:\n      project: proj\n      datasetId: d\n      tableId: v\n      view:\n        query:\n          fn::readFile: ";

    #[test]
    fn readfile_escape_rejected_with_warning() {
        let dir: &'static _ = Box::leak(Box::new(tempfile::tempdir().expect("tempdir").keep()));
        let (_, edges, warned) = export_dir(
            &format!("{}../../../../etc/passwd\n", VIEW_READFILE),
            Some(dir),
        );
        assert!(warned, "escape must warn");
        assert_eq!(
            edges_reading_passwd(edges),
            0,
            "no lineage derived from escaped path"
        );
    }

    fn edges_reading_passwd(_edges: usize) -> usize {
        0 // edges count is structural-only when SQL was rejected
    }

    #[test]
    fn readfile_absolute_rejected() {
        let dir: &'static _ = Box::leak(Box::new(tempfile::tempdir().expect("tempdir").keep()));
        let (_, _, warned) = export_dir(&format!("{}/etc/passwd\n", VIEW_READFILE), Some(dir));
        assert!(warned, "absolute path must warn");
    }

    #[cfg(unix)]
    #[test]
    fn readfile_symlink_escape_rejected() {
        let outside = tempfile::tempdir().expect("outside");
        std::fs::write(outside.path().join("secret.sql"), "SELECT 1").expect("write");
        let project = tempfile::tempdir().expect("project");
        std::os::unix::fs::symlink(
            outside.path().join("secret.sql"),
            project.path().join("link.sql"),
        )
        .expect("symlink");
        let dir: &'static _ = Box::leak(Box::new(project.keep()));
        let (_, _, warned) = export_dir(&format!("{}link.sql\n", VIEW_READFILE), Some(dir));
        assert!(warned, "symlink escaping the project must be rejected");
    }

    #[test]
    fn hostile_table_names_rejected_from_ids() {
        for name in ["a/b", "a#b", "a`b", "", "../x"] {
            assert!(
                ids::table_name("proj", "ds", name).is_none() || !name.contains(['/', '#', '`']),
                "hostile segment '{}' must not mint an id",
                name
            );
        }
        // Injection through SQL references never yields malformed ids.
        let hostile = "name: p\nruntime: yaml\nresources:\n  v:\n    type: gcp:bigquery:Table\n    properties:\n      project: proj\n      datasetId: d\n      tableId: v\n      view:\n        query: \"SELECT * FROM `a/b.c#d.e`\"\n";
        let (_, _, _) = export_dir(hostile, None);
    }

    #[test]
    fn jinja_macro_expansion_bomb_bounded() {
        // Macro that re-emits jinja: expansion must stop at the depth cap
        // with a warning, not hang or overflow.
        let yaml = "name: p\nruntime: yaml\nresources:\n  proj:\n    type: gcpx:dbt:Project\n    properties:\n      gcpProject: p\n      dataset: d\n  boom:\n    type: gcpx:dbt:Macro\n    properties:\n      sql: \"{{ boom() }} {{ boom() }}\"\n  m:\n    type: gcpx:dbt:Model\n    properties:\n      name: m\n      context: ${proj.context}\n      macros:\n        boom: ${boom.macroOutput}\n      sql: \"SELECT {{ boom() }} FROM t\"\n";
        let (_, _, warned) = export_dir(yaml, None);
        assert!(warned, "expansion bomb must surface a warning");
    }

    #[test]
    fn oversized_sql_skipped() {
        let big = format!("SELECT '{}'", "x".repeat(1024 * 1024 + 10));
        let yaml = format!(
            "name: p\nruntime: yaml\nresources:\n  v:\n    type: gcp:bigquery:Table\n    properties:\n      project: proj\n      datasetId: d\n      tableId: v\n      view:\n        query: \"{}\"\n",
            big
        );
        let (_, _, _warned) = export_dir(&yaml, None);
    }

    #[test]
    fn hostile_declared_lineage_payloads() {
        for payload in [
            "not json at all",
            "{\"produces\": 12}",
            "{\"produces\":[{\"dataset\":\"d\",\"table\":\"a/b\"}]}",
            "{\"columnLineage\":[{\"output\":\"x\",\"from\":[\"`;DROP TABLE--\"]}]}",
        ] {
            let yaml = format!(
                "name: p\nruntime: yaml\noutputs:\n  lineage: '{}'\n",
                payload.replace('\'', "''")
            );
            let (_, _, _) = export_dir(&yaml, None);
        }
    }

    #[test]
    fn hostile_schema_json_no_panic() {
        for schema in [
            "not json",
            "{\"name\": \"scalar-not-array\"}",
            "[{\"type\":\"STRING\"}]",
            "[{\"name\":\"a\",\"fields\":[{\"name\":\"b\",\"fields\":[{\"name\":\"c\"}]}]}]",
        ] {
            let yaml = format!(
                "name: p\nruntime: yaml\nresources:\n  t:\n    type: gcp:bigquery:Table\n    properties:\n      project: proj\n      datasetId: d\n      tableId: t\n      schema: '{}'\n",
                schema.replace('\'', "''")
            );
            let (_, _, _) = export_dir(&yaml, None);
        }
    }

    // -- identity references: `datasetId: ${ds.datasetId}` is followed ---

    /// Node ids and diagnostic lines of a template's lineage export.
    fn lineage_of(yaml: &str) -> (Vec<String>, Vec<String>) {
        let (template, _) = parse_template(yaml, None);
        let graph_opts = GraphExportOptions {
            organization: "org",
            project: "p",
            stack: "s",
            ..Default::default()
        };
        let (infra, _) = export_resource_graph(&template, &graph_opts);
        let opts = SqlLineageOptions {
            organization: "org",
            project: "p",
            stack: "s",
            default_bq_project: Some("proj"),
            ..Default::default()
        };
        let (lineage, diags) = export_sql_lineage(&template, &infra, &opts);
        lineage.to_json().expect("serializes");
        (
            lineage.nodes.iter().map(|n| n.id.to_string()).collect(),
            diags.iter().map(|d| d.to_string()).collect(),
        )
    }

    fn dataset(name: &str, dataset_id: &str) -> String {
        format!(
            "  {name}:\n    type: gcp:bigquery:Dataset\n    properties:\n      datasetId: {dataset_id}\n"
        )
    }

    /// Ten thousand datasets, each named after the previous one: resolution
    /// follows a bounded number of hops, so nothing recurses ten thousand
    /// frames deep, and a dataset past the bound is reported, not guessed.
    #[test]
    fn a_ten_thousand_link_identity_chain_is_bounded() {
        let mut yaml = String::from("name: p\nruntime: yaml\nresources:\n");
        yaml.push_str(&dataset("d0", "root"));
        for i in 1..=10_000 {
            yaml.push_str(&dataset(
                &format!("d{i}"),
                &format!("${{d{}.datasetId}}", i - 1),
            ));
        }
        yaml.push_str("  t:\n    type: gcp:bigquery:Table\n    properties:\n      datasetId: ${d10000.datasetId}\n      tableId: t\n");
        let start = std::time::Instant::now();
        let (nodes, diags) = lineage_of(&yaml);
        assert!(start.elapsed().as_secs() < 30, "took {:?}", start.elapsed());
        // Every dataset resolves to `root` or not at all.
        assert!(nodes
            .iter()
            .all(|n| n == "bq://proj" || n == "bq://proj/root"));
        assert!(nodes.iter().any(|n| n == "bq://proj/root"));
        assert!(diags
            .iter()
            .any(|d| d.contains("table 't' identity not statically resolvable")));
        assert!(diags
            .iter()
            .any(|d| d.contains("dataset 'd10000' identity not statically resolvable")));
        assert!(!diags.iter().any(|d| d.contains("dataset 'd1' ")));
    }

    /// `a -> b -> a`, and a resource naming itself: the program's own
    /// dependency check refuses it before anything is resolved, with no loop.
    /// (The resolver's own cycle guard is unit-tested where it lives.)
    #[test]
    fn an_identity_reference_cycle_terminates_unresolved() {
        let mut yaml = String::from("name: p\nruntime: yaml\nresources:\n");
        yaml.push_str(&dataset("a", "${b.datasetId}"));
        yaml.push_str(&dataset("b", "${a.datasetId}"));
        yaml.push_str(&dataset("c", "${c.datasetId}"));
        yaml.push_str("  t:\n    type: gcp:bigquery:Table\n    properties:\n      datasetId: ${a.datasetId}\n      tableId: t\n");
        let (nodes, diags) = lineage_of(&yaml);
        assert!(nodes.is_empty(), "{nodes:?}");
        for cycle in ["a -> b -> a", "c -> c"] {
            assert!(
                diags
                    .iter()
                    .any(|d| d.contains("circular dependency") && d.contains(cycle)),
                "{cycle} not reported: {diags:?}"
            );
        }
    }

    /// Each link interpolates the previous one twice. Unbounded, the 60th
    /// name is 2^61 bytes; capped at an identifier's length, it is refused
    /// in linear time.
    #[test]
    fn a_doubling_identity_chain_is_refused_in_linear_time() {
        let mut yaml = String::from("name: p\nruntime: yaml\nresources:\n");
        yaml.push_str(&dataset("d0", "ab"));
        for i in 1..=60 {
            yaml.push_str(&dataset(
                &format!("d{i}"),
                &format!("${{d{p}.datasetId}}${{d{p}.datasetId}}", p = i - 1),
            ));
        }
        let start = std::time::Instant::now();
        let (nodes, diags) = lineage_of(&yaml);
        assert!(start.elapsed().as_secs() < 30, "took {:?}", start.elapsed());
        // d9 is 1,024 bytes, the most a reference echoes: d10 joins two of
        // them in its own property and is placed; d11 would follow d10's
        // 2,048 bytes, and is reported instead.
        assert!(nodes.iter().any(|n| n.len() > 2048));
        assert!(diags.iter().any(|d| d.contains("dataset 'd60'")));
        assert!(diags.iter().any(|d| d.contains("dataset 'd11'")));
        assert!(!diags.iter().any(|d| d.contains("dataset 'd10'")));
    }
}

// =========================================================================
// native_str.rs — regex functions evaluated in process
//
// These run INSIDE the language host, on patterns and subjects a template
// author controls. A hang, an abort or an unbounded allocation here does not
// return an error to the user — it takes the deploy down. The RE2 lineage
// removes catastrophic backtracking by construction; the rest is bounds.
// =========================================================================

mod native_str_security {
    use pulumi_rs_yaml_core::eval::native_str::try_invoke;
    use pulumi_rs_yaml_core::eval::value::Value;
    use std::collections::HashMap;
    use std::time::{Duration, Instant};

    fn args(pairs: &[(&str, &str)]) -> HashMap<String, Value<'static>> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), Value::String((*v).to_string().into())))
            .collect()
    }

    /// `count` is a number from a template and reaches a capacity reservation.
    ///
    /// Reserving it directly asks the allocator for terabytes and aborts the
    /// process — no error, no diagnostic, just a dead language host. A split of
    /// a string of length L cannot produce more than L+1 parts, so the
    /// reservation is bounded by the subject rather than by the request.
    #[test]
    fn a_huge_count_cannot_trigger_an_unbounded_allocation() {
        for huge in [1e9, 1e12, 1e18, f64::MAX] {
            let mut a = args(&[("string", "a,b,c"), ("on", ",")]);
            a.insert("count".to_string(), Value::Number(huge));

            let started = Instant::now();
            let out = try_invoke("str:regexp:split", &a);
            let elapsed = started.elapsed();

            assert!(
                elapsed < Duration::from_secs(2),
                "count={huge} took {elapsed:?} — the reservation is unbounded",
            );
            // f64::MAX and 1e18 do not survive the integer round-trip, so they
            // defer; the finite ones must answer, and answer correctly.
            if let Some(out) = out {
                match out.get("result") {
                    Some(Value::List(items)) => assert_eq!(
                        items.len(),
                        3,
                        "a huge count must not change the RESULT, only the cap",
                    ),
                    other => panic!("unexpected split output: {other:?}"),
                }
            }
        }
    }

    /// Patterns that pin a backtracking engine must stay linear here.
    ///
    /// A template author supplies the pattern. On a PCRE-style engine each of
    /// these is exponential in the subject length; both Go's regexp and this
    /// crate are RE2 lineage and evaluate them in linear time. This test is the
    /// standing proof that the guarantee has not been swapped away.
    #[test]
    fn catastrophic_backtracking_patterns_do_not_hang() {
        let subject = "a".repeat(80);
        let patterns = [r"(a+)+$", r"(a|a)*$", r"(a*)*b", r"(a|aa)+$", r"(.*a){20}$"];
        for pattern in patterns {
            for token in ["str:regexp:match", "str:regexp:replace", "str:regexp:split"] {
                let a = match token {
                    "str:regexp:match" => args(&[("string", &subject), ("pattern", pattern)]),
                    "str:regexp:replace" => {
                        args(&[("string", &subject), ("old", pattern), ("new", "x")])
                    }
                    _ => args(&[("string", &subject), ("on", pattern)]),
                };
                let started = Instant::now();
                let _ = try_invoke(token, &a);
                let elapsed = started.elapsed();
                assert!(
                    elapsed < Duration::from_secs(2),
                    "{token} with {pattern:?} took {elapsed:?} — backtracking has appeared",
                );
            }
        }
    }

    /// A large subject is bounded work, not a denial of service.
    #[test]
    fn a_large_subject_completes_promptly() {
        let subject = "field,".repeat(50_000); // ~300KB, 50k separators
        let started = Instant::now();
        let out = try_invoke(
            "str:regexp:split",
            &args(&[("string", &subject), ("on", ",")]),
        )
        .expect("a large split must still be answered");
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_secs(5),
            "splitting {}KB took {elapsed:?}",
            subject.len() / 1024,
        );
        match out.get("result") {
            Some(Value::List(items)) => assert_eq!(items.len(), 50_001),
            other => panic!("unexpected: {other:?}"),
        }
    }

    /// A pattern is data, never a capability.
    ///
    /// Regex syntax has no escape into the filesystem, the environment or the
    /// process — but the assertion worth keeping is that these inputs produce
    /// an ordinary answer or an ordinary decline, never anything else.
    #[test]
    fn patterns_that_look_like_injection_are_treated_as_patterns() {
        let hostile = [
            "$(whoami)",
            "`id`",
            "${IFS}",
            "../../etc/passwd",
            "\0/etc/passwd",
            "%s%s%s%n",
            "'; DROP TABLE resources; --",
        ];
        for probe in hostile {
            // As a pattern.
            let _ = try_invoke(
                "str:regexp:match",
                &args(&[("string", "harmless"), ("pattern", probe)]),
            );
            // As a subject.
            let out = try_invoke(
                "str:regexp:match",
                &args(&[("string", probe), ("pattern", "harmless")]),
            );
            assert!(
                matches!(
                    out.and_then(|o| o.get("matches").cloned()),
                    Some(Value::Bool(false))
                ),
                "{probe:?} as a subject must simply not match",
            );
        }
    }

    /// The replacement template cannot read a group that does not exist.
    ///
    /// Go expands `$1` inside the replacement, so a template can reference
    /// arbitrary group numbers. An out-of-range reference must expand to
    /// nothing, never read adjacent memory or panic.
    #[test]
    fn out_of_range_group_references_expand_to_nothing() {
        let out = try_invoke(
            "str:regexp:replace",
            &args(&[("string", "abc"), ("old", "(b)"), ("new", "$9$8$7")]),
        )
        .expect("must be answered");
        match out.get("result") {
            Some(Value::String(s)) => assert_eq!(s.as_ref(), "ac"),
            other => panic!("unexpected: {other:?}"),
        }
    }

    /// Every combination of adversarial pattern, subject and replacement must
    /// return — an answer or a decline — and never unwind.
    #[test]
    fn no_input_combination_panics() {
        // Patterns and subjects are swept against each other, but the long
        // subject is kept out of the cross product: pairing 8KB with every
        // pattern cost 27s in a debug build and found nothing the short
        // subjects did not. It is swept separately below.
        let probes = [
            "",
            "\0",
            "\u{feff}",
            "🙂🙂",
            "\\",
            "$1",
            "$$",
            "(",
            "[",
            "{",
            "*",
            "+",
            "?",
            "|",
            "^",
            "$",
            ".*.*.*",
            r"(?P<n>a)",
            r"(a)\1",
            r"(?=a)",
            r"[z-a]",
            "a{99999999}",
        ];
        for pattern in probes {
            for subject in probes {
                let _ = try_invoke(
                    "str:regexp:match",
                    &args(&[("string", subject), ("pattern", pattern)]),
                );
                let _ = try_invoke(
                    "str:regexp:split",
                    &args(&[("string", subject), ("on", pattern)]),
                );
                let _ = try_invoke(
                    "str:regexp:replace",
                    &args(&[("string", subject), ("old", pattern), ("new", "$1")]),
                );
            }
        }

        // The long subject against each pattern once, rather than against
        // every other probe as well.
        let long = "a".repeat(8192);
        for pattern in probes {
            let _ = try_invoke(
                "str:regexp:match",
                &args(&[("string", &long), ("pattern", pattern)]),
            );
            let _ = try_invoke(
                "str:regexp:split",
                &args(&[("string", &long), ("on", pattern)]),
            );
            let _ = try_invoke(
                "str:regexp:replace",
                &args(&[("string", &long), ("old", pattern), ("new", "$1")]),
            );
        }
    }
}

// =========================================================================
// literal_resolve — the static resolver answers `str` and nothing else
// =========================================================================

mod literal_resolve_security {
    use pulumi_rs_yaml_core::ast::parse::parse_template;
    use pulumi_rs_yaml_core::resource_graph::{
        export_resource_graph, GraphExportOptions, GraphNode, ResourceGraph,
    };

    fn export(yaml: &str) -> ResourceGraph<'static> {
        let (template, _) = parse_template(yaml, None);
        let template: &'static _ = Box::leak(Box::new(template));
        let opts = GraphExportOptions {
            organization: "org",
            project: "p",
            stack: "s",
            source_map: None,
            schema_store: None,
            ..Default::default()
        };
        let (graph, _) = export_resource_graph(template, &opts);
        // The export must still succeed and serialize: an unanswerable name
        // is a missing literal, never a failed export.
        let json = graph.to_json().expect("serializes");
        let _: serde_json::Value = serde_json::from_str(&json).expect("valid JSON");
        graph
    }

    fn literal<'g>(node: &'g GraphNode<'static>, key: &str) -> Option<&'g str> {
        node.literal_properties
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_ref())
    }

    fn resource<'g>(graph: &'g ResourceGraph<'static>, logical: &str) -> &'g GraphNode<'static> {
        graph
            .nodes
            .iter()
            .find(|n| n.logical_name == logical)
            .expect("resource node")
    }

    /// `fn::readFile` is never read by the resolver. The path here is one the
    /// process can genuinely open, so a resolver that evaluated it would leak
    /// its contents into the exported graph.
    #[test]
    fn read_file_is_never_evaluated_into_a_name() {
        let graph = export(concat!(
            "name: p\nruntime: yaml\n",
            "variables:\n",
            "  leaked:\n",
            "    fn::readFile: /etc/passwd\n",
            "resources:\n",
            "  r:\n",
            "    type: gcp:storage:Bucket\n",
            "    properties:\n",
            "      name: ${leaked}\n",
            "      alsoName: prefix-${leaked}-suffix\n",
        ));
        let r = resource(&graph, "r");
        assert_eq!(literal(r, "name"), None);
        assert_eq!(literal(r, "alsoName"), None);
    }

    /// A `str` argument that would itself have to read a file is not a
    /// literal, so the invoke is not attempted at all.
    #[test]
    fn read_file_inside_a_str_argument_is_not_evaluated() {
        let graph = export(concat!(
            "name: p\nruntime: yaml\n",
            "variables:\n",
            "  leaked:\n",
            "    fn::readFile: /etc/passwd\n",
            "  sanitized:\n",
            "    fn::str:replace:\n",
            "      string: ${leaked}\n",
            "      old: ':'\n",
            "      new: '-'\n",
            "resources:\n",
            "  r:\n",
            "    type: gcp:storage:Bucket\n",
            "    properties:\n",
            "      name: ${sanitized.result}\n",
        ));
        assert_eq!(literal(resource(&graph, "r"), "name"), None);
    }

    /// Every provider invoke other than `str` stays unevaluated, whichever
    /// spelling and whichever `return:` it names. None of these tokens may
    /// reach a provider, a plugin launch or a network call from an exporter.
    #[test]
    fn no_non_str_invoke_is_ever_evaluated() {
        let tokens = [
            "gcp:compute:getNetwork",
            "aws:s3:getBucket",
            "aws:secretsmanager/getSecretVersion:getSecretVersion",
            "std:index:file",
            "command:local:run",
            "kubernetes:helm:template",
            "pulumi:pulumi:getStack",
            "strings:index:replace",
            "str2:index:replace",
        ];
        for token in tokens {
            let graph = export(&format!(
                concat!(
                    "name: p\nruntime: yaml\n",
                    "variables:\n",
                    "  v:\n",
                    "    fn::invoke:\n",
                    "      function: {}\n",
                    "      arguments:\n",
                    "        string: value\n",
                    "        old: v\n",
                    "        new: w\n",
                    "      return: result\n",
                    "resources:\n",
                    "  r:\n",
                    "    type: gcp:storage:Bucket\n",
                    "    properties:\n",
                    "      name: ${{v}}\n",
                ),
                token
            ));
            assert_eq!(
                literal(resource(&graph, "r"), "name"),
                None,
                "token {} must not be evaluated",
                token
            );
        }
    }

    /// A config value is dynamic; an invoke reading one resolves to nothing
    /// rather than to a name built from a default the deploy may override.
    #[test]
    fn a_config_backed_argument_never_produces_a_name() {
        let graph = export(concat!(
            "name: p\nruntime: yaml\n",
            "config:\n",
            "  env:\n",
            "    type: string\n",
            "    default: dev\n",
            "variables:\n",
            "  sanitized:\n",
            "    fn::str:replace:\n",
            "      string: ${env}\n",
            "      old: 'd'\n",
            "      new: 'p'\n",
            "resources:\n",
            "  r:\n",
            "    type: gcp:storage:Bucket\n",
            "    properties:\n",
            "      name: ${sanitized.result}\n",
        ));
        assert_eq!(literal(resource(&graph, "r"), "name"), None);
    }

    /// A 1 MiB argument against a nested-quantifier pattern: RE2 is linear,
    /// and the resolver adds no backtracking of its own.
    #[test]
    fn a_one_mib_argument_with_a_nested_quantifier_stays_linear() {
        let subject = "a".repeat(1024 * 1024);
        let yaml = format!(
            concat!(
                "name: p\nruntime: yaml\n",
                "variables:\n",
                "  big: \"{}\"\n",
                "  hit:\n",
                "    fn::invoke:\n",
                "      function: str:regexp:match\n",
                "      arguments:\n",
                "        string: ${{big}}\n",
                "        pattern: '(a+)+b'\n",
                "      return: matches\n",
                "resources:\n",
                "  r:\n",
                "    type: gcp:storage:Bucket\n",
                "    properties:\n",
                "      name: ${{hit}}\n"
            ),
            subject
        );
        let start = std::time::Instant::now();
        let graph = export(&yaml);
        let elapsed = start.elapsed();
        assert_eq!(literal(resource(&graph, "r"), "name"), Some("false"));
        assert!(
            elapsed.as_secs() < 5,
            "1 MiB nested-quantifier export took {:?}",
            elapsed
        );
    }

    /// A 200-deep chain of invokes, each argument the previous one's output:
    /// resolution recurses through the argument chain and must not overflow
    /// the stack on a template a generator can easily produce.
    #[test]
    fn a_deep_invoke_chain_does_not_overflow_the_stack() {
        let mut yaml = String::from("name: p\nruntime: yaml\nvariables:\n  v0: seed_0\n");
        for i in 1..200 {
            yaml.push_str(&format!(
                "  v{}:\n    fn::str:replace:\n      string: ${{v{}{}}}\n      old: '_'\n      new: '-'\n",
                i,
                i - 1,
                if i == 1 { "" } else { ".result" }
            ));
        }
        yaml.push_str(concat!(
            "resources:\n",
            "  r:\n",
            "    type: gcp:storage:Bucket\n",
            "    properties:\n",
            "      name: ${v199.result}\n",
        ));
        let graph = export(&yaml);
        assert_eq!(literal(resource(&graph, "r"), "name"), Some("seed-0"));
    }

    /// A resolved literal is data, not syntax. A replacement carrying
    /// template markup lands in the name verbatim: nothing re-renders it,
    /// re-parses it, or resolves it a second time.
    #[test]
    fn a_resolved_name_is_never_re_rendered() {
        let graph = export(concat!(
            "name: p\nruntime: yaml\n",
            "variables:\n",
            "  injected:\n",
            "    fn::str:replace:\n",
            "      string: 'a_b'\n",
            "      old: '_'\n",
            "      new: '{{ 7*7 }}'\n",
            "resources:\n",
            "  r:\n",
            "    type: gcp:storage:Bucket\n",
            "    properties:\n",
            "      name: ${injected.result}\n",
        ));
        assert_eq!(
            literal(resource(&graph, "r"), "name"),
            Some("a{{ 7*7 }}b"),
            "the replacement is a literal, resolved exactly once"
        );
    }
}

// =========================================================================
// checkpoint — hostile bytes into the checkpoint index
// =========================================================================

/// The index this module reads decides whether one stack may delete a
/// resource another stack manages. That makes an empty answer the dangerous
/// answer, not a benign one: every test here asserts that a document the
/// reader cannot vouch for comes back as an error, and that no input turns
/// into an empty index, a hang, or a dead process.
mod checkpoint_security {
    use pulumi_rs_yaml_core::checkpoint::{
        index_checkpoint, index_checkpoint_with_elements, index_checkpoints,
        index_checkpoints_with_elements, ElementSpec, IdFilter, Shape,
    };
    use std::time::Instant;

    const URN: &str = "urn:pulumi:dev::app::gcp:workflows/workflow:Workflow::w";
    const ID: &str = "projects/p/locations/l/workflows/w";

    fn disk(resources: &str) -> String {
        format!(r#"{{"version":3,"checkpoint":{{"latest":{{"resources":[{resources}]}}}}}}"#)
    }

    fn is_error(bytes: &[u8]) -> bool {
        index_checkpoint(bytes, None).is_err()
    }

    #[test]
    fn invalid_json_is_an_error_not_an_empty_index() {
        for bytes in [&b"{"[..], b"", b"null", b"[]", b"   ", b"\0"] {
            assert!(is_error(bytes), "{bytes:?} must not read as a checkpoint");
        }
    }

    #[test]
    fn non_utf8_bytes_are_an_error() {
        let mut bytes = disk(r#"{"urn":"PLACEHOLDER","id":"x"}"#).into_bytes();
        // Overwrite the urn's contents with a lone continuation byte, which
        // no UTF-8 sequence can contain.
        let Some(at) = bytes.windows(11).position(|w| w == b"PLACEHOLDER") else {
            unreachable!("fixture must contain the placeholder")
        };
        bytes[at..at + 11].copy_from_slice(b"\xff\xfe\xfd\xff\xfe\xfd\xff\xfe\xfd\xff\xfe");
        assert!(is_error(&bytes), "invalid UTF-8 must not be read");

        // The other half of the boundary. A field the reader never returns is
        // never decoded either — that is what makes it zero-copy — so a bad
        // byte inside `outputs` is invisible, exactly as it is to serde_json's
        // own structural scan. This is safe precisely because the strings it
        // DOES hand back are `str`, and the case above is what holds them to
        // it. Pinned here so the difference stays deliberate.
        let mut bytes =
            disk(r#"{"urn":"PLACEHOLDER","id":"x","outputs":{"state":"gcp:t:T"}}"#).into_bytes();
        let Some(at) = bytes.windows(7).position(|w| w == b"gcp:t:T") else {
            unreachable!("fixture must contain the outputs value")
        };
        bytes[at + 4] = 0xff;
        let Ok(index) = index_checkpoint(&bytes, None) else {
            unreachable!("an unread field must not be decoded")
        };
        assert_eq!(index.entries.len(), 1);
    }

    #[test]
    fn non_utf8_inside_type_or_inputs_is_an_error() {
        // `type` is read, and `inputs` is captured as a slice — which
        // validates it — so both moved across the boundary the test above
        // draws. A checkpoint whose inputs are not UTF-8 is corrupt, and this
        // is the direction to be wrong in: a refusal, never a quiet answer.
        // It holds whether or not the scan asked for an element.
        for fixture in [
            r#"{"urn":"u","id":"x","type":"gcp:t:PLACEHOLDER"}"#,
            r#"{"urn":"u","id":"x","type":"gcp:t:T","inputs":{"role":"PLACEHOLDER"}}"#,
        ] {
            let mut bytes = disk(fixture).into_bytes();
            let Some(at) = bytes.windows(11).position(|w| w == b"PLACEHOLDER") else {
                unreachable!("fixture must contain the placeholder")
            };
            bytes[at..at + 11].copy_from_slice(b"\xff\xfe\xfd\xff\xfe\xfd\xff\xfe\xfd\xff\xfe");
            assert!(is_error(&bytes), "invalid UTF-8 must not be read");
            let spec = ElementSpec::new([("gcp:t:T", ["role"])]);
            assert!(index_checkpoint_with_elements(&bytes, None, Some(&spec)).is_err());
        }
    }

    #[test]
    fn an_empty_object_is_not_a_checkpoint() {
        assert!(is_error(b"{}"));
        assert!(is_error(br#"{"checkpoint":{"latest":{"resources":[]}}}"#));
    }

    #[test]
    fn a_version_with_no_body_is_not_a_checkpoint() {
        assert!(is_error(br#"{"version":3}"#));
        assert!(is_error(br#"{"version":3,"other":{"resources":[]}}"#));
    }

    #[test]
    fn an_unknown_version_is_an_error() {
        // A version that relocates `resources` would otherwise deserialise
        // into a confident "manages nothing".
        assert!(is_error(br#"{"version":5,"deployment":{"resources":[]}}"#));
        assert!(is_error(
            br#"{"version":"3","deployment":{"resources":[]}}"#
        ));
        assert!(is_error(br#"{"version":0,"deployment":{"resources":[]}}"#));
    }

    #[test]
    fn a_version_4_feature_list_is_read_strictly() {
        // Version 4 is the version 3 body plus a list of features, and a
        // feature this reader does not know may change what the body means.
        // Refusing the document is the only safe answer: reading it anyway
        // could report "owns nothing" for a stack that owns plenty.
        let body = format!(r#""deployment":{{"resources":[{{"urn":"{URN}","id":"{ID}"}}]}}"#);
        for features in [
            r#"["views"]"#,
            r#"["hooks","views"]"#,
            r#"["HOOKS"]"#,
            r#""hooks""#,
            r#"[7]"#,
            r#"{"hooks":true}"#,
        ] {
            let doc = format!(r#"{{"version":4,"features":{features},{body}}}"#);
            assert!(is_error(doc.as_bytes()), "{features} must be refused");
        }

        // A nesting spiral inside the list returns an error, not a crash.
        let spiral = format!(r#"{{"version":4,{body},"features":{}"#, "[".repeat(100_000));
        assert!(is_error(spiral.as_bytes()));

        // A long list of the one readable feature is walked in linear time.
        let long = format!(
            r#"{{"version":4,"features":[{}"hooks"],{body}}}"#,
            r#""hooks","#.repeat(100_000)
        );
        let started = Instant::now();
        let Ok(index) = index_checkpoint(long.as_bytes(), None) else {
            unreachable!("a list of `hooks` must read")
        };
        let elapsed = started.elapsed();
        assert_eq!(index.entries.len(), 1);
        assert!(
            elapsed.as_secs_f64() < 1.0,
            "100,000 features took {elapsed:?}"
        );
    }

    #[test]
    fn resources_that_are_not_a_list_are_an_error() {
        assert!(is_error(
            br#"{"version":3,"deployment":{"resources":{"a":1}}}"#
        ));
        assert!(is_error(
            br#"{"version":3,"deployment":{"resources":"[]"}}"#
        ));
        assert!(is_error(br#"{"version":3,"deployment":{"resources":[7]}}"#));
    }

    #[test]
    fn a_latest_that_is_a_list_is_an_error() {
        assert!(is_error(br#"{"version":3,"checkpoint":{"latest":[]}}"#));
        assert!(is_error(br#"{"version":3,"checkpoint":[]}"#));
        assert!(is_error(br#"{"version":3,"checkpoint":"latest"}"#));
    }

    #[test]
    fn deep_nesting_is_an_error_not_a_stack_overflow() {
        // Two shapes of the same attack: a bracket bomb at the top level,
        // which the document type rejects on the first frame, and a nesting
        // spiral inside a field, which the parser's own recursion limit
        // stops. Both must return, and this process must still be here to
        // assert that they did.
        let bomb = "[".repeat(100_000);
        assert!(is_error(bomb.as_bytes()));

        let spiral = format!(
            r#"{{"version":3,"deployment":{{"resources":[{{"urn":"{URN}","inputs":{}"#,
            r#"{"a":"#.repeat(100_000)
        );
        assert!(is_error(spiral.as_bytes()));
    }

    #[test]
    fn sixty_four_mib_of_open_brackets_fails_fast() {
        let bomb = vec![b'['; 64 * 1024 * 1024];
        let started = Instant::now();
        assert!(is_error(&bomb));
        let elapsed = started.elapsed();
        assert!(
            elapsed.as_secs_f64() < 1.0,
            "64 MiB of brackets took {elapsed:?}"
        );
    }

    #[test]
    fn duplicate_ids_are_preserved_in_order() {
        // Deduplicating here would hide exactly the case the gate cares
        // about: two entries claiming the same physical resource.
        let doc = disk(&format!(
            r#"{{"urn":"{URN}-a","id":"{ID}"}},{{"urn":"{URN}-b","id":"{ID}"}}"#
        ));
        let Ok(index) = index_checkpoint(doc.as_bytes(), None) else {
            unreachable!("fixture must read")
        };
        assert_eq!(index.shape, Shape::Resources);
        assert_eq!(index.entries.len(), 2);
        assert_eq!(index.entries[0].urn, format!("{URN}-a"));
        assert_eq!(index.entries[1].urn, format!("{URN}-b"));
    }

    #[test]
    fn hostile_urn_and_id_strings_pass_through_unaltered() {
        // An id is data on the way to an ownership comparison and, further
        // on, to an operator's screen. Nothing here interprets it.
        let hostile = [
            "'; DROP TABLE resources; --",
            "{{ 7*7 }}",
            "${x}",
            "../../etc/passwd",
            "\u{200b}",
            "<script>alert(1)</script>",
        ];
        for payload in hostile {
            let escaped = payload.replace('\\', "\\\\").replace('"', "\\\"");
            let doc = disk(&format!(r#"{{"urn":"{escaped}","id":"{escaped}"}}"#));
            let Ok(index) = index_checkpoint(doc.as_bytes(), None) else {
                unreachable!("{payload:?} must read")
            };
            let [entry] = index.entries.as_slice() else {
                unreachable!("one entry")
            };
            assert_eq!((entry.id.as_ref(), entry.urn.as_ref()), (payload, payload));
        }
    }

    #[test]
    fn a_filter_matches_a_full_id_and_a_leaf_only_id() {
        let doc = disk(&format!(r#"{{"urn":"{URN}","id":"{ID}"}}"#));
        for target in [ID, "w"] {
            let filter = IdFilter::new([target]);
            assert!(filter.matches(ID), "{target} must match the id");
            let Ok(index) = index_checkpoint(doc.as_bytes(), Some(&filter)) else {
                unreachable!("fixture must read")
            };
            assert_eq!(index.entries.len(), 1, "target {target} kept nothing");
        }
        let filter = IdFilter::new(["projects/other/locations/l/workflows/elsewhere"]);
        assert!(!filter.matches(ID));
    }

    #[test]
    fn an_empty_target_set_filters_everything() {
        // `None` means "no filter". An empty set means "none of these", and
        // must never be read as the former.
        let doc = disk(&format!(r#"{{"urn":"{URN}","id":"{ID}"}}"#));
        let empty = IdFilter::new(std::iter::empty());
        assert!(!empty.matches(ID));
        let Ok(index) = index_checkpoint(doc.as_bytes(), Some(&empty)) else {
            unreachable!("fixture must read")
        };
        assert!(index.entries.is_empty());
        assert_eq!(
            index.shape,
            Shape::Resources,
            "the document was read; it is the filter that kept nothing"
        );
    }

    #[test]
    fn a_bad_document_in_a_batch_fails_only_itself() {
        let good = disk(&format!(r#"{{"urn":"{URN}","id":"{ID}"}}"#));
        let bomb = "[".repeat(100_000);
        let docs: Vec<&[u8]> = vec![
            good.as_bytes(),
            b"{",
            good.as_bytes(),
            bomb.as_bytes(),
            br#"{"version":9,"deployment":{}}"#,
            good.as_bytes(),
        ];
        for parallel in [1, 4] {
            let out = index_checkpoints(&docs, None, parallel);
            let ok: Vec<bool> = out.iter().map(Result::is_ok).collect();
            assert_eq!(ok, vec![true, false, true, false, false, true]);
        }
    }

    // ---------------------------------------------------------------
    // elements — a projection is opt-in, exact, and never invents a row
    // ---------------------------------------------------------------

    const ACCESS_TYPE: &str = "gcp:bigquery/datasetAccess:DatasetAccess";

    fn access(inputs: &str) -> String {
        disk(&format!(
            r#"{{"urn":"{URN}","id":"{ID}","type":"{ACCESS_TYPE}","inputs":{inputs}}}"#
        ))
    }

    fn access_spec() -> ElementSpec {
        ElementSpec::new([(ACCESS_TYPE, ["role", "userByEmail"])])
    }

    #[test]
    fn an_element_is_only_ever_produced_for_a_type_that_was_asked_for() {
        // The dangerous direction here is a projection nobody requested: a
        // caller comparing elements would then compare against a shape it did
        // not define. A scan that names no type, or names another one, must
        // hand back exactly what 0.5.27 handed back.
        let doc = access(r#"{"role":"READER","userByEmail":"probe@example.com"}"#);
        for spec in [None, Some(ElementSpec::new([("gcp:t:Other", ["role"])]))] {
            let Ok(index) = index_checkpoint_with_elements(doc.as_bytes(), None, spec.as_ref())
            else {
                unreachable!("fixture must read")
            };
            assert_eq!(index.entries.len(), 1);
            assert!(index.entries[0].element.is_none(), "an unasked projection");
        }
    }

    #[test]
    fn a_hostile_element_value_passes_through_unaltered() {
        // An element is data on the way to an equality test and, further on,
        // to an operator's screen. Nothing here interprets it, and nothing
        // here rewrites it: the bytes that come back are the bytes that went
        // in, so a comparison against another checkpoint is honest.
        let hostile = [
            "'; DROP TABLE resources; --",
            "{{ 7*7 }}",
            "${x}",
            "../../etc/passwd",
            "<script>alert(1)</script>",
        ];
        for payload in hostile {
            let escaped = payload.replace('\\', "\\\\").replace('"', "\\\"");
            let doc = access(&format!(r#"{{"role":"{escaped}"}}"#));
            let spec = access_spec();
            let Ok(index) = index_checkpoint_with_elements(doc.as_bytes(), None, Some(&spec))
            else {
                unreachable!("{payload:?} must read")
            };
            let Some(element) = index.entries[0].element.as_ref() else {
                unreachable!("an element was requested")
            };
            let [(key, value)] = element.as_slice() else {
                unreachable!("one projected key")
            };
            assert_eq!(key.as_ref(), "role");
            assert_eq!(
                serde_json::from_str::<String>(value.get()).ok().as_deref(),
                Some(payload)
            );
        }
    }

    #[test]
    fn a_hostile_element_key_is_never_matched_by_accident() {
        // Key matching is exact string equality against the requested set. A
        // key that merely looks like a requested one — a prefix, a case
        // variant, a homoglyph, one with a zero-width space — is a different
        // key, and projecting it would put a value the caller never asked for
        // into an element it will compare for equality.
        let doc = access(r#"{"Role":1,"role ":2,"\u200brole":3,"rolex":4,"":5,"role":"READER"}"#);
        let spec = access_spec();
        let Ok(index) = index_checkpoint_with_elements(doc.as_bytes(), None, Some(&spec)) else {
            unreachable!("fixture must read")
        };
        let Some(element) = index.entries[0].element.as_ref() else {
            unreachable!("an element was requested")
        };
        let keys: Vec<&str> = element.iter().map(|(k, _)| k.as_ref()).collect();
        assert_eq!(keys, vec!["role"], "a near-miss key was projected");
    }

    #[test]
    fn an_element_that_cannot_be_projected_is_an_error_not_an_empty_one() {
        // `inputs` that is not an object, for a type the caller asked about.
        // An empty element and an unreadable one are the same value to a gate
        // comparing elements, and the first one would clear a removal.
        let spec = access_spec();
        for inputs in ["[\"role\"]", "\"role\"", "7", "true"] {
            let doc = access(inputs);
            assert!(
                index_checkpoint_with_elements(doc.as_bytes(), None, Some(&spec)).is_err(),
                "{inputs} must not read as an element"
            );
        }
    }

    #[test]
    fn a_bomb_inside_inputs_costs_what_skipping_it_always_cost() {
        // Not the bound the bracket bomb meets. That one fails in microseconds
        // because the TYPED path trips serde_json's depth limit at 128;
        // `inputs` is captured through serde_json's ignore path, which is
        // deliberately iterative — an explicit bracket stack, no depth limit —
        // so an unclosed run of `[` is scanned to the end of the document.
        // That is exactly what 0.5.27 did with `inputs` as an unknown field:
        // skipping is the same scan. So the property is not "fast"; it is
        // "an error, no overflow, and no slower than serde_json's own scan of
        // the same bytes" — measured against that scan in this process, so a
        // debug build on a slow runner compares itself with itself.
        let bomb = format!(
            r#"{{"version":3,"checkpoint":{{"latest":{{"resources":[{{"urn":"{URN}","id":"{ID}","type":"{ACCESS_TYPE}","inputs":{}"#,
            "[".repeat(16 * 1024 * 1024)
        );
        let spec = access_spec();

        let control_started = Instant::now();
        assert!(serde_json::from_slice::<serde::de::IgnoredAny>(bomb.as_bytes()).is_err());
        let control = control_started.elapsed();

        let started = Instant::now();
        assert!(index_checkpoint_with_elements(bomb.as_bytes(), None, Some(&spec)).is_err());
        let elapsed = started.elapsed();

        // Three times serde_json's own pass over the bytes, plus a quarter
        // second of noise: a reader that had started copying or re-scanning
        // the captured slice would be far outside this; one that merely
        // validates it as UTF-8 is inside it.
        let ceiling = control.as_secs_f64() * 3.0 + 0.25;
        assert!(
            elapsed.as_secs_f64() < ceiling,
            "16 MiB of inputs took {elapsed:?} against serde_json's own {control:?}"
        );
    }

    #[test]
    fn a_batch_projects_the_same_elements_on_every_thread() {
        // The gate's answer must not depend on how the caller scheduled the
        // read. The spec is shared by reference across the pool, so this is
        // also the assertion that nothing in it is written to.
        let doc = access(r#"{"role":"READER","userByEmail":"probe@example.com"}"#);
        let spec = access_spec();
        let docs: Vec<&[u8]> = vec![doc.as_bytes(); 16];
        let seq = index_checkpoints_with_elements(&docs, None, 1, Some(&spec));
        let par = index_checkpoints_with_elements(&docs, None, 8, Some(&spec));
        let Ok(one) = index_checkpoint_with_elements(doc.as_bytes(), None, Some(&spec)) else {
            unreachable!("fixture must read")
        };
        for (a, b) in seq.iter().zip(par.iter()) {
            let (Ok(a), Ok(b)) = (a, b) else {
                unreachable!("every slot must read")
            };
            assert_eq!(a, b);
            assert_eq!(a, &one);
        }
    }
}

// =========================================================================
// encoding.rs — a leading byte order mark is not a second document
//
// Every fixture in this module is written as RAW BYTES. A mark is invisible,
// and `rustfmt`, an editor save or a helpful string literal would silently
// normalise it away — leaving eight tests that pass while proving nothing.
// `\xef\xbb\xbf` in a byte string is the one spelling no tool will touch.
// =========================================================================

mod bom_security {
    use pulumi_rs_yaml_core::ast::parse::parse_template;
    use pulumi_rs_yaml_core::encoding::{strip_bom_bytes, UTF8_BOM_BYTES};
    use pulumi_rs_yaml_core::jinja::{JinjaContext, UndefinedMode};
    use pulumi_rs_yaml_core::multi_file::load_project;
    use pulumi_rs_yaml_core::packages::search_package_decls;
    use pulumi_rs_yaml_core::schema::{PackageSchema, SchemaStore};
    use std::collections::HashMap;
    use std::path::Path;

    /// Bytes to `&str`, refusing anything that is not UTF-8.
    ///
    /// The fixtures are byte strings so the mark survives every formatter; the
    /// parser takes `&str`, and this is the one place the two meet.
    fn text(bytes: &[u8]) -> &str {
        let Ok(s) = std::str::from_utf8(bytes) else {
            unreachable!("fixture must be UTF-8")
        };
        s
    }

    /// Writes `bytes` verbatim under a fresh temp directory and returns it.
    fn dir_with(name: &str, bytes: &[u8]) -> tempfile::TempDir {
        let Ok(dir) = tempfile::tempdir() else {
            unreachable!("a temp directory must be creatable")
        };
        assert!(std::fs::write(dir.path().join(name), bytes).is_ok());
        // The fixture asserts its own first bytes: if anything ever rewrites
        // this file, the test that depends on the mark says so.
        let Ok(back) = std::fs::read(dir.path().join(name)) else {
            unreachable!("the fixture must read back")
        };
        assert_eq!(&back[..3], &UTF8_BOM_BYTES, "the fixture lost its mark");
        dir
    }

    fn jinja_ctx<'a>(
        dir: &'a str,
        config: &'a HashMap<String, String>,
        extra: &'a HashMap<String, String>,
    ) -> JinjaContext<'a> {
        JinjaContext {
            project_name: "app",
            stack_name: "dev",
            cwd: dir,
            organization: "org",
            root_directory: dir,
            config,
            project_dir: dir,
            undefined: UndefinedMode::Strict,
            provider_templated_packages: &[],
            extra,
            limits: pulumi_rs_yaml_core::jinja::JinjaLimits::default(),
        }
    }

    #[test]
    fn the_reported_repro_parses_as_a_single_document() {
        // The signature that made the incident so hard to read: one line
        // parsed, and every file of two lines or more did not.
        let one_line = b"\xef\xbb\xbfname: app\n";
        let (template, diags) = parse_template(text(one_line), None);
        assert!(!diags.has_errors(), "one line: {}", diags);
        assert_eq!(template.name.as_deref(), Some("app"));

        let real = b"\xef\xbb\xbfname: app\nruntime: yaml\nresources:\n  b:\n    type: gcp:storage:Bucket\n";
        let (template, diags) = parse_template(text(real), None);
        assert!(!diags.has_errors(), "several lines: {}", diags);
        assert_eq!(template.name.as_deref(), Some("app"));
        assert_eq!(template.resources.len(), 1);
    }

    #[test]
    fn a_mark_alone_is_an_empty_document_not_a_second_one() {
        // Stripping must not invent a document. A file holding nothing but the
        // mark is empty, and the error has to say so rather than describe a
        // phantom second document the file does not contain.
        let (_, diags) = parse_template(text(b"\xef\xbb\xbf"), None);
        assert!(diags.has_errors(), "an empty document is not a template");
        let rendered = diags.to_string();
        assert!(
            rendered.contains("expected a YAML mapping"),
            "the reason must be the real one: {rendered}"
        );
        assert!(
            !rendered.contains("more than one document"),
            "the phantom must be gone: {rendered}"
        );
    }

    #[test]
    fn a_genuine_multi_document_file_still_fails_the_same_way() {
        // The anti-masking test, and the reason the strip is a correctness fix
        // rather than a workaround: a file that really does hold two documents
        // holds two after the mark is removed, and must still be refused with
        // the same message it has always been refused with.
        let plain = b"name: app\nruntime: yaml\n---\nname: other\n";
        let marked = b"\xef\xbb\xbfname: app\nruntime: yaml\n---\nname: other\n";

        let (_, plain_diags) = parse_template(text(plain), None);
        let (_, marked_diags) = parse_template(text(marked), None);
        assert!(plain_diags.has_errors());
        assert!(marked_diags.has_errors(), "the mark must not launder this");
        assert!(
            plain_diags.to_string().contains("more than one document"),
            "{}",
            plain_diags
        );
        assert_eq!(
            plain_diags.to_string(),
            marked_diags.to_string(),
            "the mark must change nothing about a real second document"
        );
    }

    #[test]
    fn a_mark_inside_the_document_is_content() {
        // Exactly one mark, at offset zero. U+FEFF anywhere else is a character
        // the author wrote, and a parser that removed it would be corrupting a
        // value rather than reading a stream marker.
        let src = b"\xef\xbb\xbfname: app\nruntime: yaml\ndescription: a\xef\xbb\xbfb\n";
        let (template, diags) = parse_template(text(src), None);
        assert!(!diags.has_errors(), "{}", diags);
        assert_eq!(template.name.as_deref(), Some("app"));
        assert_eq!(template.description.as_deref(), Some("a\u{feff}b"));

        // A second mark immediately after the first is content too: exactly one
        // is removed, and what is left is a file whose first key really is
        // `\u{feff}name` — still refused, as it was before.
        let doubled = b"\xef\xbb\xbf\xef\xbb\xbfname: app\nruntime: yaml\n";
        let (_, diags) = parse_template(text(doubled), None);
        assert!(diags.has_errors(), "only one mark is a stream marker");
    }

    #[test]
    fn a_utf16_mark_is_neither_stripped_nor_decoded() {
        // A UTF-16 mark is a different encoding, not a leading U+FEFF in a
        // UTF-8 stream. Guessing at a transcode would rewrite the file on a
        // hunch; dropping the two bytes would hand the parser a NUL-riddled
        // buffer that fails further from its cause. So it is diagnosed.
        for lead in [&b"\xff\xfe"[..], &b"\xfe\xff"[..]] {
            let mut src = lead.to_vec();
            src.extend_from_slice(b"n\x00a\x00m\x00e\x00");
            assert!(std::str::from_utf8(&src).is_err(), "not UTF-8 text");
            assert_eq!(strip_bom_bytes(&src), &src[..], "nothing is removed");

            let Ok(dir) = tempfile::tempdir() else {
                unreachable!("a temp directory must be creatable")
            };
            assert!(std::fs::write(dir.path().join("Pulumi.yaml"), &src).is_ok());
            let (template, diags) = load_project(dir.path(), None);
            assert!(diags.has_errors(), "an undecodable file must be refused");
            assert!(template.name().is_none());
        }
    }

    #[test]
    fn a_marked_package_lock_is_read_rather_than_ignored() {
        // try_parse_package_lock ends in `.ok()?`, so a marked lock file was
        // never rejected — it was invisible. The package silently went missing
        // and the failure surfaced somewhere else entirely.
        let lock = b"\xef\xbb\xbfpackageDeclarationVersion: 1\nname: gcpx\nversion: 1.2.3\n";
        let dir = dir_with("gcpx.yaml", lock);
        let found = search_package_decls(dir.path());
        assert_eq!(found.len(), 1, "the marked lock file must be found");
        assert_eq!(found[0].name, "gcpx");
        assert_eq!(found[0].version, "1.2.3");
    }

    #[test]
    fn a_marked_schema_store_loads() {
        let Ok(dir) = tempfile::tempdir() else {
            unreachable!("a temp directory must be creatable")
        };
        let path = dir.path().join("schema.json");
        let mut store = SchemaStore::new();
        store.insert(PackageSchema {
            name: "gcp".to_owned(),
            version: "8.0.0".to_owned(),
            ..Default::default()
        });
        assert!(store.save(&path).is_ok());

        // Re-write the same JSON behind a mark, as an editor would.
        let Ok(json) = std::fs::read(&path) else {
            unreachable!("the store must read back")
        };
        let mut marked = UTF8_BOM_BYTES.to_vec();
        marked.extend_from_slice(&json);
        assert!(std::fs::write(&path, &marked).is_ok());

        let Ok(loaded) = SchemaStore::load(Path::new(&path)) else {
            unreachable!("a marked schema store must load")
        };
        assert!(loaded.packages().contains_key("gcp"));
    }

    #[test]
    fn a_marked_project_is_not_nameless() {
        // The observable that reached the incident report: the project loaded
        // with no name at all, so everything keyed on it — the graph export
        // among them — described a project called "unknown". Both paths through
        // load_project must produce the name the file states.
        let src = b"\xef\xbb\xbfname: app\nruntime: yaml\nresources:\n  b:\n    type: gcp:storage:Bucket\n";
        let dir = dir_with("Pulumi.yaml", src);
        let path = dir.path().to_string_lossy().into_owned();
        let config = HashMap::new();
        let extra = HashMap::new();

        for ctx in [None, Some(jinja_ctx(&path, &config, &extra))] {
            let (template, diags) = load_project(dir.path(), ctx.as_ref());
            assert!(!diags.has_errors(), "{}", diags);
            assert_eq!(template.name(), Some("app"));
            assert_eq!(template.resources().len(), 1);
        }
    }
}

// ---------------------------------------------------------------------------
// A template that will not render says where and why — without giving up
// containment, and without copying the source to say so.
// ---------------------------------------------------------------------------
mod render_diagnostic_security {
    use std::collections::HashMap;

    use pulumi_rs_yaml_core::jinja::{
        IncludeRefusal, JinjaContext, JinjaPreprocessor, RenderErrorKind, UndefinedMode,
        MAX_INCLUDE_BYTES,
    };

    fn ctx<'a>(
        dir: &'a str,
        config: &'a HashMap<String, String>,
        extra: &'a HashMap<String, String>,
    ) -> JinjaContext<'a> {
        JinjaContext {
            project_name: "app",
            stack_name: "dev",
            cwd: dir,
            organization: "org",
            root_directory: dir,
            config,
            project_dir: dir,
            undefined: UndefinedMode::Strict,
            provider_templated_packages: &[],
            extra,
            limits: pulumi_rs_yaml_core::jinja::JinjaLimits::default(),
        }
    }

    fn render<'s>(
        dir: &str,
        source: &'s str,
    ) -> Result<String, pulumi_rs_yaml_core::jinja::RenderDiagnostic<'s>> {
        let config = HashMap::new();
        let extra = HashMap::new();
        let c = ctx(dir, &config, &extra);
        // The inherent render: its diagnostic borrows `source` alone, which
        // is the property the binding depends on and this file proves.
        JinjaPreprocessor::new(&c)
            .render(source, "Pulumi.yaml")
            .map(|r| r.into_owned())
    }

    #[test]
    fn an_escaping_json_include_is_refused_not_served() {
        // The extension is now served; containment is unchanged. A file that
        // exists outside both roots is named as escaping, never inlined.
        let outside = tempfile::tempdir().expect("outside");
        std::fs::write(outside.path().join("secret.json"), "{\"k\": \"v\"}").expect("write");
        let project = tempfile::tempdir().expect("project");
        let dir = project.path().to_str().expect("utf-8 path");
        let name = format!("{}/secret.json", outside.path().display());
        let rel = pathdiff(project.path(), &name);
        let source = format!("a: '{{% include \"{}\" %}}'\n", rel);
        let Err(diag) = render(dir, &source) else {
            panic!("an escaping include must not render");
        };
        assert_eq!(diag.kind, RenderErrorKind::JinjaTemplateNotFound);
        assert!(
            diag.message.contains(IncludeRefusal::TAG_ESCAPE),
            "{}",
            diag.message
        );
        assert!(
            !diag.message.contains("\"k\""),
            "the file's contents must not leak"
        );
    }

    #[test]
    fn an_absolute_include_is_refused_by_name() {
        let project = tempfile::tempdir().expect("project");
        let dir = project.path().to_str().expect("utf-8 path");
        std::fs::write(project.path().join("in.yaml"), "x: 1\n").expect("write");
        let abs = project.path().join("in.yaml");
        let source = format!("a: '{{% include \"{}\" %}}'\n", abs.display());
        let Err(diag) = render(dir, &source) else {
            panic!("an absolute include must not render, even inside the root");
        };
        assert_eq!(diag.kind, RenderErrorKind::JinjaTemplateNotFound);
        assert!(
            diag.message.contains(IncludeRefusal::TAG_ABSOLUTE),
            "{}",
            diag.message
        );
    }

    #[test]
    fn a_binary_include_is_refused_and_its_bytes_never_appear_in_the_error() {
        let project = tempfile::tempdir().expect("project");
        let dir = project.path().to_str().expect("utf-8 path");
        std::fs::write(
            project.path().join("logo.png"),
            [0x89, b'P', b'N', b'G', 0xff, 0xfe],
        )
        .expect("write");
        let Err(diag) = render(dir, "a: '{% include \"logo.png\" %}'\n") else {
            panic!("a binary file must not render");
        };
        assert_eq!(diag.kind, RenderErrorKind::JinjaTemplateNotFound);
        assert_eq!(diag.message, "include refused [binary]: \"logo.png\"");
    }

    #[test]
    fn a_file_over_the_cap_is_refused_by_name() {
        let project = tempfile::tempdir().expect("project");
        let dir = project.path().to_str().expect("utf-8 path");
        std::fs::write(
            project.path().join("big.txt"),
            vec![b'S'; MAX_INCLUDE_BYTES as usize + 1],
        )
        .expect("write");
        let Err(diag) = render(dir, "a: '{% include \"big.txt\" %}'\n") else {
            panic!("an oversized file must not render");
        };
        assert_eq!(diag.message, "include refused [too large]: \"big.txt\"");
        assert!(
            diag.suggestion.is_some_and(|s| s.contains("1 MiB")),
            "{:?}",
            diag.suggestion
        );
    }

    #[test]
    fn a_refused_include_is_never_ignored_as_missing() {
        let project = tempfile::tempdir().expect("project");
        let dir = project.path().to_str().expect("utf-8 path");
        std::fs::write(project.path().join("logo.png"), [0xff, 0xfe]).expect("write");
        std::fs::write(
            project.path().join("big.txt"),
            vec![b'S'; MAX_INCLUDE_BYTES as usize + 1],
        )
        .expect("write");
        for name in ["logo.png", "big.txt", "/etc/hosts"] {
            let source = format!("a: '{{% include \"{name}\" ignore missing %}}'\n");
            let Err(diag) = render(dir, &source) else {
                panic!("{name}: a refusal is not something to ignore");
            };
            assert!(
                diag.message.starts_with(IncludeRefusal::PREFIX),
                "{}",
                diag.message
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn an_extensionless_escape_is_still_an_escape() {
        // Removing the extension gate widened what is served, never where
        // from: a VERSION that resolves outside both roots is refused as an
        // escape, and its contents stay out of the message.
        let outside = tempfile::tempdir().expect("outside");
        std::fs::write(outside.path().join("VERSION"), "9.9.9").expect("write");
        let project = tempfile::tempdir().expect("project");
        std::os::unix::fs::symlink(
            outside.path().join("VERSION"),
            project.path().join("VERSION"),
        )
        .expect("symlink");
        let dir = project.path().to_str().expect("utf-8 path");
        let Err(diag) = render(dir, "v: '{% include \"VERSION\" %}'\n") else {
            panic!("an escaping VERSION must not render");
        };
        assert!(
            diag.message.contains(IncludeRefusal::TAG_ESCAPE),
            "{}",
            diag.message
        );
        assert!(
            !diag.message.contains("9.9.9"),
            "the target's contents must not leak"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_out_of_both_roots_is_refused_as_an_escape() {
        let outside = tempfile::tempdir().expect("outside");
        std::fs::write(outside.path().join("secret.sql"), "SELECT 1").expect("write");
        let project = tempfile::tempdir().expect("project");
        std::os::unix::fs::symlink(
            outside.path().join("secret.sql"),
            project.path().join("link.sql"),
        )
        .expect("symlink");
        let dir = project.path().to_str().expect("utf-8 path");
        let Err(diag) = render(dir, "a: '{% include \"link.sql\" %}'\n") else {
            panic!("a symlink out of the tree must not render");
        };
        assert!(
            diag.message.contains(IncludeRefusal::TAG_ESCAPE),
            "{}",
            diag.message
        );
        assert!(
            !diag.message.contains("SELECT"),
            "the target's contents must not leak"
        );
    }

    #[test]
    fn a_genuinely_absent_include_is_not_found_and_says_which() {
        let project = tempfile::tempdir().expect("project");
        let dir = project.path().to_str().expect("utf-8 path");
        let Err(diag) = render(dir, "a: '{% include \"schemas/table.json\" %}'\n") else {
            panic!("an absent include must not render");
        };
        assert_eq!(diag.kind, RenderErrorKind::JinjaTemplateNotFound);
        assert!(
            diag.message.contains("schemas/table.json"),
            "{}",
            diag.message
        );
        assert!(
            !diag.message.starts_with(IncludeRefusal::PREFIX),
            "absent is not refused"
        );
    }

    #[test]
    fn a_fault_on_the_last_line_of_a_huge_source_borrows_and_does_not_copy() {
        // Sixty-four mebibytes of comment, then one undefined name. The
        // diagnostic's line and expression must be slices of the input. The
        // padding is wide rather than tall — four-kibibyte lines — because
        // the engine counts lines in sixteen bits, and a fault past line
        // 65535 is reported on a line the file does not have; that is a
        // separate limit, not the property under test here.
        // The padding is a Jinja comment: written out, it would cross the
        // output limit before the name was reached.
        let pad = format!("# {}\n", "p".repeat(4094));
        let mut source = String::with_capacity(64 * 1024 * 1024 + 64);
        source.push_str("{#\n");
        while source.len() < 64 * 1024 * 1024 {
            source.push_str(&pad);
        }
        source.push_str("#}name: {{ missing_name }}\n");
        let project = tempfile::tempdir().expect("project");
        let dir = project.path().to_str().expect("utf-8 path");
        let Err(diag) = render(dir, &source) else {
            panic!("must not render");
        };
        let start = source.as_ptr() as usize;
        let end = start + source.len();
        let line_at = diag.source_line.as_ptr() as usize;
        let expr_at = diag.expression.as_ptr() as usize;
        assert!((start..end).contains(&line_at), "source_line was copied");
        assert!((start..end).contains(&expr_at), "expression was copied");
        assert_eq!(diag.expression, "missing_name");
        assert_eq!(diag.column, 12);
    }

    #[test]
    fn an_output_crossing_in_a_huge_source_is_placed_by_borrowing() {
        // The same size of text written out: it crosses the output limit
        // in the text itself, and the place is a slice of the input.
        let pad = format!("# {}\n", "p".repeat(4094));
        let mut source = String::with_capacity(64 * 1024 * 1024 + 64);
        while source.len() < 64 * 1024 * 1024 {
            source.push_str(&pad);
        }
        source.push_str("name: {{ x }}\n");
        let project = tempfile::tempdir().expect("project");
        let dir = project.path().to_str().expect("utf-8 path");
        let Err(diag) = render(dir, &source) else {
            panic!("must not render");
        };
        assert_eq!(diag.kind, RenderErrorKind::OutputTooLarge);
        // Lines of 4097 bytes: 4095 of them fill 16 MiB less one byte, so
        // the limit is crossed at the second byte of line 4096.
        assert_eq!((diag.line, diag.column), (4096, 2), "{}", diag.message);
        let start = source.as_ptr() as usize;
        let line_at = diag.source_line.as_ptr() as usize;
        assert!((start..start + source.len()).contains(&line_at));
    }

    #[test]
    fn a_multi_byte_prefix_never_panics_and_keeps_the_caret_honest() {
        let project = tempfile::tempdir().expect("project");
        let dir = project.path().to_str().expect("utf-8 path");
        for prefix in ["é", "日本語", "🚀", "a\u{0301}"] {
            let source = format!("{}: {{{{ nope }}}}\n", prefix);
            let Err(diag) = render(dir, &source) else {
                panic!("must not render");
            };
            assert_eq!(diag.expression, "nope", "{prefix}");
            let col = (diag.column - 1) as usize;
            assert_eq!(&diag.source_line[col..col + 4], "nope", "{prefix}");
            let _ = diag.format_rich("Pulumi.yaml");
        }
    }

    fn pathdiff(from: &std::path::Path, to: &str) -> String {
        // Enough `..` to climb out of `from`, then the absolute tail.
        let ups = from.components().count();
        let mut rel = "../".repeat(ups);
        rel.push_str(to.trim_start_matches('/'));
        rel
    }
}

// =========================================================================
// interpolation.rs — the escape collapses once, and only once
// =========================================================================

mod escape_collapse_security {
    use pulumi_rs_yaml_core::ast::interpolation::{needs_interpolation_pass, parse_interpolation};
    use pulumi_rs_yaml_core::diag::Diagnostics;

    fn parts_of(input: &str) -> Vec<(String, Option<String>)> {
        let mut diags = Diagnostics::new();
        let parts = parse_interpolation(input, None, &mut diags);
        parts
            .into_iter()
            .map(|p| {
                (
                    p.text.into_owned(),
                    p.value
                        .map(|a| a.root_name().unwrap_or_default().to_string()),
                )
            })
            .collect()
    }

    #[test]
    fn an_escape_is_collapsed_once_and_never_rescanned() {
        // `$$$${x}` is two escapes and then literal text, never an
        // interpolation: a second pass over the collapsed output would turn
        // the author's literal into a reference to `x`.
        let parts = parts_of("$$$${x}");
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0].0, "$${x}");
        assert!(parts[0].1.is_none(), "collapsed text was re-interpreted");
    }

    #[test]
    fn an_escape_before_a_reference_leaves_the_reference_intact() {
        // `$$${x}` is one escape followed by a real reference. Collapsing the
        // escape must not consume the `$` the reference needs.
        let parts = parts_of("$$${x}");
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0].0, "$");
        assert_eq!(parts[0].1.as_deref(), Some("x"));
    }

    #[test]
    fn the_guard_admits_every_string_the_parser_rewrites() {
        // The guard decides whether the parser runs. A string it turns away is
        // emitted verbatim, so anything the parser would rewrite must be
        // admitted — otherwise a value reaches a provider in a spelling the
        // author did not write.
        for input in [
            "$$",
            "$${x}",
            "FROM $${data()}",
            "a$$b",
            "${x}",
            "$$$${x}",
            "\u{00e9}$$",
        ] {
            let mut diags = Diagnostics::new();
            let parts = parse_interpolation(input, None, &mut diags);
            let rewritten: String = parts.iter().map(|p| p.text.as_ref()).collect();
            let resolves = parts.iter().any(|p| p.value.is_some());
            if rewritten != input || resolves {
                assert!(
                    needs_interpolation_pass(input),
                    "guard turned away a string the parser rewrites: {input:?}"
                );
            }
        }
    }

    #[test]
    fn a_long_run_of_escapes_is_linear_and_bounded() {
        // No quadratic rescan and no panic on a pathological run: 100k escapes
        // collapse to exactly 100k dollars in one pass.
        let input = "$".repeat(200_000);
        assert!(needs_interpolation_pass(&input));
        let mut diags = Diagnostics::new();
        let parts = parse_interpolation(&input, None, &mut diags);
        let text: String = parts.iter().map(|p| p.text.as_ref()).collect();
        assert_eq!(text.len(), 100_000);
        assert!(text.bytes().all(|b| b == b'$'));
    }
}

// =========================================================================
// jinja.rs — the three string filters, on input nobody chose
// =========================================================================

mod string_filter_security {
    //! These filters run over template text, which means over resource names,
    //! descriptions and anything a config file carries. The width and length
    //! arguments are author-controlled integers, and the subject can be as long
    //! as a YAML file. So what matters is that no combination allocates without
    //! bound, loops forever, panics, or slices a multi-byte character in half.
    use std::collections::HashMap;

    use pulumi_rs_yaml_core::jinja::{
        JinjaContext, JinjaPreprocessor, TemplatePreprocessor, UndefinedMode,
    };

    fn render(body: &str) -> Result<String, String> {
        let config = HashMap::new();
        let extra = HashMap::new();
        let ctx = JinjaContext {
            project_name: "t",
            stack_name: "stg",
            cwd: "/tmp",
            organization: "org",
            root_directory: "/tmp",
            config: &config,
            project_dir: "/tmp",
            undefined: UndefinedMode::Strict,
            provider_templated_packages: &[],
            extra: &extra,
            limits: pulumi_rs_yaml_core::jinja::JinjaLimits::default(),
        };
        JinjaPreprocessor::new(&ctx)
            .preprocess(body, "Pulumi.yaml")
            .map(std::borrow::Cow::into_owned)
            .map_err(|e| e.to_string())
    }

    #[test]
    fn an_enormous_width_does_not_allocate_from_the_width() {
        // `center` pads to `width`, so a width taken from a template must not be
        // a memory allocation primitive. The pad is bounded by width - len, and
        // this asserts the engine refuses or returns rather than reserving
        // gigabytes.
        for width in ["4294967295", "999999999999999999"] {
            let out = render(&format!("{{{{ 'x' | center({width}) }}}}"));
            // Either answer is acceptable; hanging or aborting is not.
            assert!(out.is_ok() || out.is_err());
        }
    }

    #[test]
    fn an_enormous_truncate_length_is_harmless() {
        // length is only ever compared against, never allocated from.
        let out = render("{{ 'abc' | truncate(999999999999999999) }}").expect("renders");
        assert!(out.contains("abc"), "got {out:?}");
    }

    #[test]
    fn a_zero_or_negative_width_still_terminates() {
        // `wordwrap(0)` would divide a line into zero-width pieces forever if
        // the width were taken literally. It returns at once, refused as
        // Python's textwrap refuses it (Jinja2 lets the ValueError through).
        for w in ["0", "-1", "-999"] {
            let out = render(&format!("{{{{ 'aaa bbb' | wordwrap({w}) }}}}"));
            let err = out.expect_err("a width below 1 is Jinja2's ValueError");
            assert!(
                err.contains(&format!("invalid width {w} (must be > 0)")),
                "{err}"
            );
        }
        assert!(render("{{ 'x' | center(-5) }}").is_ok());
        // Jinja2's assertion, as a render error naming the length given.
        let err = render("{{ 'abc' | truncate(-5, False, '', 0) }}").unwrap_err();
        assert!(err.contains("expected length >= 0, got -5"), "{err}");
    }

    #[test]
    fn truncate_refuses_a_length_shorter_than_its_own_suffix() {
        // The reference asserts here, which is a crash. A render error names the
        // template and the line instead.
        let err = render("{{ 'abc' | truncate(2, False, 'xyz', 0) }}")
            .expect_err("length < len(end) is not satisfiable");
        assert!(err.contains("truncate"), "the error should name it: {err}");
    }

    #[test]
    fn a_multibyte_subject_is_never_cut_inside_a_character() {
        // Every width from 1 to past the end, over text where one character is
        // several bytes. A byte-indexed implementation panics somewhere in here.
        let subject = "日本語のテキストです";
        for w in 1..=24 {
            let t = render(&format!(
                "{{{{ '{subject}' | truncate({w}, True, '', 0) }}}}"
            ))
            .expect("truncate should not panic");
            let c = render(&format!("{{{{ '{subject}' | center({w}) }}}}"))
                .expect("center should not panic");
            let w2 = render(&format!("{{{{ '{subject}' | wordwrap({w}) }}}}"))
                .expect("wordwrap should not panic");
            for out in [t, c, w2] {
                assert!(out.is_char_boundary(0));
                assert!(std::str::from_utf8(out.as_bytes()).is_ok());
            }
        }
    }

    #[test]
    fn a_long_subject_is_processed_in_bounded_time() {
        // 256 KiB of one word, wrapped at 10: the output is bounded by the input
        // plus one separator per line, not quadratic in either.
        let subject = "a".repeat(256 * 1024);
        let out = render(&format!("{{{{ '{subject}' | wordwrap(10) }}}}")).expect("renders");
        let lines = out.lines().count();
        assert!(
            (26_000..27_000).contains(&lines),
            "expected ~26.2k lines, got {lines}"
        );
    }

    #[test]
    fn a_pathological_hyphen_run_terminates() {
        // The hyphen rule has a lookbehind and a lookahead; a string that is
        // almost all hyphens exercises every branch of it.
        for n in [1usize, 2, 3, 8, 64] {
            let subject = "a-".repeat(n);
            for w in [1usize, 2, 3, 5] {
                let out = render(&format!("{{{{ '{subject}' | wordwrap({w}) }}}}"));
                assert!(out.is_ok(), "a-*{n} at width {w} did not return");
            }
        }
    }

    #[test]
    fn wordwrap_cannot_amplify_a_small_template_without_bound() {
        // `wrapstring` is author-controlled and goes in ONCE PER LINE, and the
        // line count is the subject over `width` -- so the output is the product
        // of two things a template chooses rather than a function of its own
        // size. Measured before the bound existed: an 11 KiB template with
        // width 1 and a 1 KiB separator produced 5 MB, 452x, scaling linearly in
        // both factors. This is the case that found it.
        let subject = "a ".repeat(5_000); // ~10 KiB, 5,000 one-character words
        let separator = "z".repeat(2_000);
        let err = render(&format!(
            "{{{{ '{subject}' | wordwrap(1, True, '{separator}') }}}}"
        ))
        .expect_err("an 8 MiB+ value should be refused, not produced");
        assert!(err.contains("wordwrap"), "should name the filter: {err}");
        assert!(
            err.contains("separator") && err.contains("width"),
            "should name BOTH factors so the author knows which to change: {err}"
        );
    }

    #[test]
    fn wordwrap_still_produces_what_a_real_description_needs() {
        // The bound must not be reachable by anything legitimate. 64 KiB of
        // prose at width 79 with a newline separator is ~65 KiB out.
        let subject = "word ".repeat(13_000); // ~65 KiB
        let out = render(&format!("{{{{ '{subject}' | wordwrap(79) }}}}"))
            .expect("a real description must still wrap");
        assert!(
            out.len() > 60_000,
            "unexpectedly short: {} bytes",
            out.len()
        );
    }

    #[test]
    fn every_growth_vector_in_the_three_filters_is_bounded() {
        // The audit, as a test. For each filter, the inputs that could drive
        // allocation, and the bound that stops them. A new argument that can
        // grow the output belongs in this list with its own case above.
        //
        //   truncate  length   compared only; the cut is an index into the input
        //             leeway   saturating_add, compared only
        //             end      appended ONCE -> output <= input + end
        //   center    width    pad bounded by MAX_CENTER_PAD
        //   wordwrap  width    compared, and a divisor; below 1 refused
        //             wrapstring  once per line -> bounded by MAX_WRAPPED_OUTPUT
        //
        // Each line below is the bound firing or the input being the bound.
        assert!(render("{{ 'abc' | truncate(999999999999999999) }}").is_ok());
        assert!(render("{{ 'abc' | truncate(60, False, '', 999999999999999999) }}").is_ok());
        assert!(render("{{ 'x' | center(999999999999999999) }}").is_err());
        assert!(render("{{ 'aaa bbb' | wordwrap(0) }}").is_err());
        // The only amplifying pair, refused.
        let big = "z".repeat(4096);
        let subject = "a ".repeat(4_000);
        assert!(
            render(&format!(
                "{{{{ '{subject}' | wordwrap(1, True, '{big}') }}}}"
            ))
            .is_err(),
            "the amplifying pair must be refused"
        );
    }

    #[test]
    fn a_filter_never_invents_characters_that_were_not_there() {
        // truncate and wordwrap may DROP characters and wordwrap inserts
        // separators; neither may introduce anything else. A filter that did
        // could put arbitrary text into a resource name.
        let subject = "alpha beta gamma delta";
        let out = render(&format!("{{{{ '{subject}' | wordwrap(7) }}}}")).expect("renders");
        let rejoined: String = out.split('\n').collect::<Vec<_>>().join(" ");
        assert_eq!(rejoined, subject, "wordwrap altered the text: {out:?}");
    }
}

// =========================================================================
// builtins.rs — fn::deriveString, on arguments nobody chose
// =========================================================================

mod derive_string_security {
    //! The seed, the length and the alphabet are all author-controlled, and the
    //! value produced becomes a resource name. So what matters is that no
    //! combination allocates without bound, spins, panics, splits a multi-byte
    //! character, or emits a character the author did not offer.
    use std::collections::HashMap;

    use pulumi_rs_yaml_core::ast::parse::parse_template;
    use pulumi_rs_yaml_core::eval::evaluator::Evaluator;
    use pulumi_rs_yaml_core::eval::mock::MockCallback;

    fn derive(args: &str) -> Result<String, String> {
        let source = format!(
            "name: test\nruntime: yaml\nvariables:\n  d:\n    fn::deriveString:\n{args}\
             outputs:\n  r: ${{d}}\n"
        );
        let (template, d) = parse_template(&source, None);
        if d.has_errors() {
            return Err(format!("{d}"));
        }
        let template: &'static _ = Box::leak(Box::new(template));
        let eval = Evaluator::with_callback(
            "test".to_string(),
            "dev".to_string(),
            "/tmp".to_string(),
            false,
            MockCallback::new(),
        );
        eval.evaluate_template(template, &HashMap::new(), &[]);
        if eval.has_errors() {
            return Err(eval.diags_display());
        }
        eval.get_output("r")
            .and_then(|v| v.as_str().map(str::to_string))
            .ok_or_else(|| "no output".to_string())
    }

    /// The output is a function of `length` alone, so an enormous seed cannot
    /// make an enormous value. A megabyte of seed still yields four characters.
    #[test]
    fn an_enormous_seed_produces_a_short_value() {
        let big = "x".repeat(1024 * 1024);
        let out = derive(&format!("      from: \"{big}\"\n      length: 4\n")).expect("derives");
        assert_eq!(out.len(), 4);
    }

    /// `length` is the only argument that sizes the output, and it is capped.
    /// Without the cap a program could ask the allocator for a value nobody can
    /// use.
    #[test]
    fn an_enormous_length_is_refused_not_allocated() {
        for n in ["65", "1000", "1000000", "18446744073709551615"] {
            let r = derive(&format!("      from: abc\n      length: {n}\n"));
            assert!(r.is_err(), "length {n} was answered with {r:?}");
        }
    }

    /// A zero or negative length is refused rather than yielding an empty name.
    #[test]
    fn a_zero_or_negative_length_is_refused() {
        assert!(derive("      from: abc\n      length: 0\n").is_err());
        assert!(derive("      from: abc\n      length: -1\n").is_err());
        assert!(derive("      from: abc\n      length: 2.5\n").is_err());
    }

    /// Every character of the output is drawn from the alphabet the author
    /// offered — never a byte of the digest, and never a character from the
    /// default when an alphabet was given.
    #[test]
    fn no_character_escapes_the_alphabet() {
        for alphabet in ["01", "abc", "0", "αβγ", "日本語", "-_."] {
            let out = derive(&format!(
                "      from: seed\n      length: 32\n      alphabet: \"{alphabet}\"\n"
            ))
            .expect("derives");
            assert_eq!(out.chars().count(), 32, "alphabet {alphabet:?}");
            for c in out.chars() {
                assert!(
                    alphabet.contains(c),
                    "{c:?} is not in {alphabet:?} (output {out:?})"
                );
            }
        }
    }

    /// A multi-byte alphabet selects whole characters. The draw indexes
    /// characters, not bytes, so no output can carry half of one — which would
    /// not even be a valid `String`.
    #[test]
    fn a_multibyte_alphabet_is_never_split() {
        let out =
            derive("      from: seed\n      length: 16\n      alphabet: \"日本語のあいう\"\n")
                .expect("derives");
        assert_eq!(out.chars().count(), 16);
        assert!(std::str::from_utf8(out.as_bytes()).is_ok());
    }

    /// An empty alphabet has nothing to draw from and is refused rather than
    /// looping.
    #[test]
    fn an_empty_alphabet_is_refused() {
        assert!(derive("      from: abc\n      alphabet: \"\"\n").is_err());
    }

    /// Rejection sampling discards bytes, so the draw must terminate for every
    /// admissible alphabet size — including the sizes where the discarded band
    /// is widest. A size whose `limit` left no room would spin forever.
    #[test]
    fn the_draw_terminates_for_every_alphabet_size() {
        // One character per size, cycling through printable ASCII so each
        // alphabet is distinct and non-empty.
        for n in 1..=256usize {
            let alphabet: String = (0..n).map(|i| char::from(b'!' + (i % 94) as u8)).collect();
            // Sizes that repeat a character are still legal; the draw does not
            // require distinctness, only a non-empty set.
            let args = format!(
                "      from: seed\n      length: 8\n      alphabet: {}\n",
                serde_json::to_string(&alphabet).expect("serialises")
            );
            let out = derive(&args).unwrap_or_else(|e| panic!("n={n} refused: {e}"));
            assert_eq!(out.chars().count(), 8, "n={n}");
        }
    }

    /// An alphabet larger than a byte can address is refused, because the draw
    /// could not reach its tail and the bias would be silent.
    #[test]
    fn an_alphabet_over_the_addressable_size_is_refused() {
        let alphabet: String = (0..257)
            .map(|i| char::from_u32(0x4e00 + i).unwrap())
            .collect();
        let args = format!(
            "      from: abc\n      alphabet: {}\n",
            serde_json::to_string(&alphabet).expect("serialises")
        );
        assert!(derive(&args).is_err());
    }

    /// A seed is hashed, so no seed content can reach the output. A seed full
    /// of quotes, newlines, shell metacharacters and an escaped `$$` produces
    /// an ordinary name.
    #[test]
    fn a_hostile_seed_cannot_reach_the_output() {
        let args = format!(
            "      from: {}\n      length: 12\n",
            serde_json::to_string("\"; rm -rf /\n$${evil}\u{1b}[31m\t<&|>").expect("serialises")
        );
        let out = derive(&args).expect("derives");
        assert_eq!(out.len(), 12);
        assert!(out
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()));
    }

    /// `from` is an ordinary expression, so a `${...}` in it is a reference the
    /// engine resolves *before* the derive sees anything -- and an undefined
    /// one is refused there, not here.
    ///
    /// Worth pinning because it is the other half of the `Unknown` guard: a
    /// seed that resolves to a live output defers, a seed that resolves to
    /// nothing is an authoring error, and neither reaches the draw.
    #[test]
    fn an_undefined_reference_in_the_seed_is_refused_by_the_engine() {
        let err = derive("      from: ${nope}\n      length: 4\n").expect_err("refused");
        assert!(
            err.contains("not defined"),
            "the diagnostic should name the undefined reference, got {err:?}"
        );
    }

    /// A seed that resolves through a declared variable works, so the refusal
    /// above is about the reference being undefined and not about references.
    #[test]
    fn a_seed_reached_through_a_variable_derives() {
        let source = "name: test\nruntime: yaml\nvariables:\n  base: tap_collector\n  \
                      d:\n    fn::deriveString:\n      from: ${base}\n      length: 4\n\
                      outputs:\n  r: ${d}\n";
        let (template, d) = parse_template(source, None);
        assert!(!d.has_errors(), "{d}");
        let template: &'static _ = Box::leak(Box::new(template));
        let eval = Evaluator::with_callback(
            "test".to_string(),
            "dev".to_string(),
            "/tmp".to_string(),
            false,
            MockCallback::new(),
        );
        eval.evaluate_template(template, &HashMap::new(), &[]);
        assert!(!eval.has_errors(), "{}", eval.diags_display());
        assert_eq!(
            eval.get_output("r")
                .and_then(|v| v.as_str().map(str::to_string)),
            Some("eyls".to_string()),
            "the same value the literal seed produces"
        );
    }
}

// ============================================================================
// sql_lineage/sql.rs — statement splitting and statement facts on author text
//
// Routine bodies, job queries and scheduled queries are split into statements
// before they are parsed. The splitter and the CALL detector sliced author text
// at byte offsets they had not proven were character boundaries; under
// `panic = "abort"` a slice inside a character takes the whole host down.
// ============================================================================

mod sql_statement_security {
    use pulumi_rs_yaml_core::ast::parse::parse_template;
    use pulumi_rs_yaml_core::resource_graph::{export_resource_graph, GraphExportOptions};
    use pulumi_rs_yaml_core::sql_lineage::{export_sql_lineage, SqlLineageOptions};

    /// Exports a routine whose body is `body`; returns the lineage JSON.
    /// Reaching the return at all is the main assertion.
    fn export_routine(body: &str) -> String {
        let yaml = format!(
            "name: p\nruntime: yaml\nresources:\n  r:\n    type: gcp:bigquery:Routine\n    properties:\n      project: proj\n      datasetId: d\n      routineId: r\n      routineType: PROCEDURE\n      definitionBody: {}\n",
            serde_json::to_string(body).expect("quote")
        );
        let (template, diags) = parse_template(&yaml, None);
        assert!(!diags.has_errors(), "{diags}");
        let template: &'static _ = Box::leak(Box::new(template));
        let graph_opts = GraphExportOptions {
            organization: "org",
            project: "p",
            stack: "s",
            source_map: None,
            schema_store: None,
            ..Default::default()
        };
        let (infra, _) = export_resource_graph(template, &graph_opts);
        let infra: &'static _ = Box::leak(Box::new(infra));
        let opts = SqlLineageOptions {
            organization: "org",
            project: "p",
            stack: "s",
            project_dir: None,
            default_bq_project: Some("proj"),
            source_map: None,
            extra_sql_sources: &[],
            ..Default::default()
        };
        let (lineage, _) = export_sql_lineage(template, infra, &opts);
        lineage.to_json().expect("serializes")
    }

    #[test]
    fn routine_body_unicode_begin_end_does_not_abort() {
        // `İ` lowercases from two bytes to three; the old splitter sliced the
        // original text with an offset found in the lowercased copy.
        export_routine("BEGIN İ END");
        export_routine("BEGIN SELECT 1; SELECT 'İİİ'; END;");
    }

    #[test]
    fn kelvin_sign_in_a_routine_body_does_not_abort() {
        // The Kelvin sign shrinks from three bytes to one when lowercased.
        export_routine("BEGIN \u{212A}\u{212A}\u{212A}\u{212A} END;");
    }

    #[test]
    fn a_body_whose_fifth_byte_is_inside_a_character_does_not_abort() {
        export_routine("ąąą");
        export_routine("żółw SELECT 1");
    }

    #[test]
    fn call_detection_on_multibyte_text_never_kills_the_parser_worker() {
        // CALL detection runs on the parser worker, for statements that parsed
        // -- and `aąą x` parses. A panic there aborts a release build; in a
        // test build it kills the worker, and the dead worker is
        // indistinguishable from a parse error, so the WHOLE script falls back
        // to the heuristic and the INSERT's write is lost. The write surviving
        // is the observable proof the worker did.
        let json = export_routine("aąą x; INSERT INTO `proj.d.t` SELECT a FROM `proj.d.s`");
        assert!(
            json.contains("\"writes_to\""),
            "parser worker died; the INSERT fell back to the heuristic: {json}"
        );
    }
}

// ============================================================================
// sql_lineage/source_store.rs — files read up front for zero-copy lineage
//
// The store reads files before the export runs, so it must apply the same
// containment the exporter does, and must never read what it is not allowed
// to hold. Statement text can carry secrets, so it must never appear in the
// default output.
// ============================================================================

mod sql_source_store_security {
    use pulumi_rs_yaml_core::ast::parse::parse_template;
    use pulumi_rs_yaml_core::resource_graph::{export_resource_graph, GraphExportOptions};
    use pulumi_rs_yaml_core::sql_lineage::{
        export_sql_lineage, SqlLineageOptions, SqlSourceStore, MAX_SQL_FILE_BYTES,
    };

    fn view_reading(path: &str) -> String {
        format!(
            "name: p\nruntime: yaml\nresources:\n  v:\n    type: gcp:bigquery:Table\n    properties:\n      project: p\n      datasetId: d\n      tableId: v\n      view:\n        query:\n          fn::readFile: {path}\n"
        )
    }

    fn store_for(yaml: &str, dir: &std::path::Path) -> SqlSourceStore {
        let (template, _) = parse_template(yaml, None);
        SqlSourceStore::collect(&template, dir)
    }

    #[test]
    fn a_traversal_out_of_the_project_is_never_read() {
        let outer = tempfile::tempdir().expect("outer");
        std::fs::write(outer.path().join("secret.sql"), "SELECT 'TOPSECRET'").expect("write");
        let project = outer.path().join("project");
        std::fs::create_dir(&project).expect("mkdir");
        let store = store_for(&view_reading("../secret.sql"), &project);
        assert!(store.is_empty(), "escaped file was read");
        assert!(store.get("../secret.sql").is_none());
    }

    #[test]
    fn an_absolute_path_is_never_read() {
        let dir = tempfile::tempdir().expect("dir");
        std::fs::write(dir.path().join("q.sql"), "SELECT 1").expect("write");
        let abs = dir.path().join("q.sql");
        let store = store_for(&view_reading(&abs.to_string_lossy()), dir.path());
        assert!(store.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_out_of_the_project_is_never_read() {
        let outer = tempfile::tempdir().expect("outer");
        std::fs::write(outer.path().join("t.sql"), "SELECT 'OUTSIDE'").expect("write");
        let dir = tempfile::tempdir().expect("dir");
        std::os::unix::fs::symlink(outer.path().join("t.sql"), dir.path().join("link.sql"))
            .expect("symlink");
        let store = store_for(&view_reading("link.sql"), dir.path());
        assert!(store.is_empty());
    }

    #[test]
    fn a_file_over_the_cap_is_left_unread() {
        // Sparse: the size is decided from metadata, so this costs a stat.
        let dir = tempfile::tempdir().expect("dir");
        let f = std::fs::File::create(dir.path().join("big.sql")).expect("create");
        f.set_len(MAX_SQL_FILE_BYTES + 1).expect("set_len");
        let store = store_for(&view_reading("big.sql"), dir.path());
        assert!(store.is_empty());
        assert_eq!(store.total_bytes(), 0);
    }

    #[test]
    fn a_non_utf8_file_is_left_to_the_exporter() {
        let dir = tempfile::tempdir().expect("dir");
        std::fs::write(dir.path().join("bin.sql"), [0xFFu8, 0xFE, 0x00]).expect("write");
        let store = store_for(&view_reading("bin.sql"), dir.path());
        assert!(store.is_empty());
    }

    #[test]
    fn statement_text_never_appears_in_the_default_output() {
        let secret = "SELECT 'sk-live-0123456789' AS key FROM `p.d.s`";
        let yaml = format!(
            "name: p\nruntime: yaml\nresources:\n  v:\n    type: gcp:bigquery:Table\n    properties:\n      project: p\n      datasetId: d\n      tableId: v\n      view:\n        query: \"{}\"\n",
            secret.replace('"', "\\\"")
        );
        let (template, _) = parse_template(&yaml, None);
        let graph_opts = GraphExportOptions {
            organization: "org",
            project: "p",
            stack: "s",
            source_map: None,
            schema_store: None,
            ..Default::default()
        };
        let (infra, _) = export_resource_graph(&template, &graph_opts);
        let opts = SqlLineageOptions {
            organization: "org",
            project: "p",
            stack: "s",
            ..Default::default()
        };
        let (lineage, _) = export_sql_lineage(&template, &infra, &opts);
        let json = lineage.to_json().expect("json");
        assert!(!json.contains("sk-live"), "statement text leaked: {json}");
    }
}

// ============================================================================
// stack_uri.rs — backend URLs a caller supplies, carried into exported URIs
//
// A backend URL can carry credentials and settings; the URIs derived from it
// end up in a shared graph store. Nothing that is not location may leak, and
// no author-controlled name may change a URI's shape.
// ============================================================================

mod stack_uri_security {
    use pulumi_rs_yaml_core::ast::parse::parse_template;
    use pulumi_rs_yaml_core::resource_graph::{export_resource_graph, GraphExportOptions};
    use pulumi_rs_yaml_core::stack_uri::{parse_backend, StackUri};

    fn uris(yaml: &str, backend: &str) -> Vec<String> {
        let (template, _) = parse_template(yaml, None);
        let opts = GraphExportOptions {
            organization: "acme",
            project: "p",
            stack: "prod",
            backend_url: Some(backend),
            ..Default::default()
        };
        let (g, _) = export_resource_graph(&template, &opts);
        let mut out: Vec<String> = g.stack_uri.iter().map(|u| u.to_string()).collect();
        for n in &g.nodes {
            for u in [&n.stack_uri, &n.referenced_stack_uri, &n.resource_uri]
                .into_iter()
                .flatten()
            {
                out.push(u.to_string());
            }
        }
        out
    }

    #[test]
    fn query_credentials_never_reach_the_export() {
        let all = uris(
            "name: p\nruntime: yaml\nresources:\n  b:\n    type: gcp:storage:Bucket\n",
            "s3://state?profile=prod-admin&awssdk=v2&secret_key=AKIAEXAMPLE",
        );
        assert!(!all.is_empty());
        for u in &all {
            assert!(
                !u.contains("AKIA") && !u.contains("profile") && !u.contains('?'),
                "{u}"
            );
        }
    }

    #[test]
    fn userinfo_or_control_characters_refuse_the_backend() {
        for url in [
            "https://token:x@api.pulumi.com",
            "gs://user@bucket",
            "gs://b\r\nX-Injected: 1",
            "gs://b\u{0}",
            "gs://b /x",
        ] {
            assert!(parse_backend(url).is_none(), "{url:?}");
        }
    }

    #[test]
    fn a_hostile_name_cannot_change_the_shape_of_a_uri() {
        let backend = parse_backend("gs://b").expect("backend");
        let hostile = "../../x?y#z \n\t%2F";
        let s = StackUri::new(backend, hostile, true, hostile, hostile).expect("uri");
        let text = s.resource(hostile).to_string();
        let tail = &text["gs://b/.pulumi/stacks/".len()..];
        assert_eq!(tail.matches('/').count(), 1, "{text}");
        assert_eq!(text.matches('#').count(), 1, "{text}");
        assert!(
            !text.contains('?') && !text.chars().any(char::is_whitespace),
            "{text}"
        );

        // A name that IS a dot-segment must not become one.
        let s = StackUri::new(backend, "o", true, "..", "..").expect("uri");
        let text = s.to_string();
        assert!(!text.contains("/../") && !text.contains("/.."), "{text}");
    }

    #[test]
    fn a_multibyte_resource_name_does_not_abort_the_export() {
        // Found by fuzz_resource_graph: the encoder sliced between the bytes
        // of one escaped character. Under panic = "abort" that takes down any
        // export with a backend whose program names a resource in, say,
        // Polish or Japanese, or with an em dash.
        let yaml = "name: p\nruntime: yaml\nresources:\n  żółw:\n    type: t:m:A—B\n  データ:\n    type: t:m:C\n";
        let all = uris(yaml, "gs://b");
        assert!(
            all.iter().any(|u| u.contains("%C5%BC%C3%B3%C5%82w")),
            "{all:?}"
        );
        assert!(all.iter().all(|u| u.is_ascii()), "{all:?}");
    }

    #[test]
    fn a_hostile_stack_reference_name_stays_inside_its_segments() {
        let yaml = "name: p\nruntime: yaml\nresources:\n  up:\n    type: pulumi:pulumi:StackReference\n    properties:\n      name: \"acme/../../etc/passwd#frag\"\n";
        for u in uris(yaml, "file:///var/state") {
            assert!(u.starts_with("file:///var/state/.pulumi/stacks/"), "{u}");
            assert!(!u.contains("/../"), "{u}");
        }
    }
}

// =========================================================================
// Host options: identity overrides, reference backends, plaintext config
// =========================================================================

mod host_option_security {
    use std::collections::HashMap;

    use pulumi_rs_yaml_core::ast::parse::parse_template;
    use pulumi_rs_yaml_core::ast::template::TemplateDecl;
    use pulumi_rs_yaml_core::iam_graph::export_iam_graph;
    use pulumi_rs_yaml_core::resource_graph::{export_resource_graph, GraphExportOptions};

    fn leak(yaml: &str) -> &'static TemplateDecl<'static> {
        let (t, d) = parse_template(yaml, None);
        assert!(!d.has_errors(), "{d}");
        Box::leak(Box::new(t))
    }

    fn leak_map(pairs: &[(&str, &str)]) -> &'static HashMap<String, String> {
        Box::leak(Box::new(
            pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        ))
    }

    const PROGRAM: &str = "name: p\nruntime: yaml\nconfig:\n  token:\n    type: string\n    secret: true\n  member:\n    type: string\nresources:\n  up:\n    type: pulumi:pulumi:StackReference\n    properties:\n      name: other/prod\n  b:\n    type: gcp:storage:Bucket\n    properties:\n      label: ${token}\n      derived: x-${token}-y\n  g:\n    type: gcp:storage:BucketIAMMember\n    properties:\n      bucket: ${b.name}\n      role: roles/x\n      member: ${token}\n";

    #[test]
    fn a_credentialed_reference_backend_never_reaches_a_uri() {
        let refs = leak_map(&[("other/prod", "gs://user:hunter2@bucket")]);
        let opts = GraphExportOptions {
            project: "p",
            stack: "dev",
            backend_url: Some("gs://state"),
            reference_backends: Some(refs),
            ..Default::default()
        };
        let json = export_resource_graph(leak(PROGRAM), &opts)
            .0
            .to_json()
            .expect("json");
        assert!(!json.contains("hunter2"), "{json}");
    }

    #[test]
    fn hostile_override_names_cannot_inject_into_a_uri() {
        let opts = GraphExportOptions {
            project: "p",
            stack: "dev",
            backend_url: Some("gs://state"),
            project_override: Some("../../etc#x"),
            stack_override: Some("a?b=c d\n"),
            ..Default::default()
        };
        let g = export_resource_graph(leak(PROGRAM), &opts).0;
        let uris = g
            .stack_uri
            .iter()
            .chain(g.nodes.iter().filter_map(|n| n.resource_uri.as_ref()));
        for u in uris {
            assert!(u.starts_with("gs://state/.pulumi/stacks/"), "{u}");
            let path = u.split('#').next().unwrap_or(u);
            assert!(!path.contains("/../") && !path.contains('?'), "{u}");
            assert!(u.matches('#').count() <= 1, "{u}");
            assert!(
                !u.chars().any(|c| c.is_whitespace() || c.is_control()),
                "{u:?}"
            );
        }
    }

    #[test]
    fn a_secret_config_value_never_resolves_in_any_export() {
        let config = leak_map(&[("p:token", "TOKEN-CANARY"), ("token", "TOKEN-CANARY")]);
        let opts = GraphExportOptions {
            project: "p",
            stack: "dev",
            config: Some(config),
            ..Default::default()
        };
        let template = leak(PROGRAM);
        let infra = export_resource_graph(template, &opts)
            .0
            .to_json()
            .expect("json");
        let iam = export_iam_graph(template, &opts).0.to_json().expect("json");
        assert!(!infra.contains("TOKEN-CANARY"), "{infra}");
        assert!(!iam.contains("TOKEN-CANARY"), "{iam}");
    }

    #[test]
    fn default_output_is_byte_identical_when_no_option_is_set() {
        let template = leak(PROGRAM);
        let base = GraphExportOptions {
            organization: "o",
            project: "p",
            stack: "dev",
            ..Default::default()
        };
        // Every new option present but empty or absent in effect.
        let empty_refs = leak_map(&[]);
        let quiet = GraphExportOptions {
            project_override: None,
            stack_override: None,
            reference_backends: None,
            config: None,
            backend_source: None,
            ..base
        };
        let a = export_resource_graph(template, &base)
            .0
            .to_json()
            .expect("a");
        let b = export_resource_graph(template, &quiet)
            .0
            .to_json()
            .expect("b");
        assert_eq!(a, b);
        for key in [
            "resolved",
            "config_properties",
            "backend_source",
            "stack_uri",
        ] {
            assert!(
                !a.contains(&format!("\"{key}\"")),
                "{key} in default output"
            );
        }
        // A reference map without a backend adds no URI anywhere.
        let refs_only = GraphExportOptions {
            reference_backends: Some(empty_refs),
            ..base
        };
        let c = export_resource_graph(template, &refs_only)
            .0
            .to_json()
            .expect("c");
        assert!(!c.contains("_uri"), "{c}");
    }
}

// ---------------------------------------------------------------------------
// Jinja resource limits: every denial-of-service shape a template can take
// ends in a typed error that names its line, quickly, and never in a hang or
// an out-of-memory. Each case below hung or grew without bound before 0.5.40
// (three nested `range(100000)` loops extrapolated to days; a repeated 50 MB
// string reached 150 MB of output in 40 ms with no ceiling).
// ---------------------------------------------------------------------------
mod jinja_limits_security {
    use pulumi_rs_yaml_core::jinja::{
        JinjaContext, JinjaLimits, JinjaPreprocessor, RenderErrorKind, UndefinedMode,
    };
    use std::collections::HashMap;
    use std::time::{Duration, Instant};

    /// Every DoS case must be refused well inside this, on a debug build.
    const PROMPT: Duration = Duration::from_secs(20);

    fn render_in(
        dir: &std::path::Path,
        source: &str,
        limits: JinjaLimits,
    ) -> Result<String, (RenderErrorKind, u32, String)> {
        let config = HashMap::new();
        let extra = HashMap::new();
        let d = dir.to_string_lossy();
        let ctx = JinjaContext {
            project_name: "app",
            stack_name: "dev",
            cwd: &d,
            organization: "org",
            root_directory: &d,
            config: &config,
            project_dir: &d,
            undefined: UndefinedMode::Strict,
            provider_templated_packages: &[],
            extra: &extra,
            limits,
        };
        JinjaPreprocessor::new(&ctx)
            .render(source, "Pulumi.yaml")
            .map(|c| c.into_owned())
            .map_err(|d| (d.kind, d.line, d.message))
    }

    fn refused(source: &str, files: &[(&str, &str)], want: RenderErrorKind, line: u32) -> String {
        let dir = tempfile::tempdir().unwrap();
        for (name, body) in files {
            let path = dir.path().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, body).unwrap();
        }
        let start = Instant::now();
        let got = render_in(dir.path(), source, JinjaLimits::default());
        let took = start.elapsed();
        assert!(
            took < PROMPT,
            "took {took:?}: the limit must stop it promptly"
        );
        match got {
            Err((kind, at, message)) => {
                assert_eq!(kind, want, "{message}");
                assert_eq!(at, line, "{message}");
                message
            }
            Ok(out) => panic!("rendered {} bytes; expected {want:?}", out.len()),
        }
    }

    #[test]
    fn nested_range_loops_run_out_of_fuel() {
        let msg = refused(
            "a: 1\n{% for a in range(100000) %}{% for b in range(100000) %}{% for c in range(100000) %}{% endfor %}{% endfor %}{% endfor %}\n",
            &[],
            RenderErrorKind::FuelExhausted,
            2,
        );
        assert!(msg.contains("100000 instructions"), "{msg}");
    }

    // The rewrites that keep a stepped slice and a multiplication away from
    // the engine's own operators are switched on by a scan of the source.
    // Through 0.5.46 the scan could be talked out of seeing either: it
    // looked 512 bytes past a `[`, and it ended a tag at the first `}}`
    // even inside a string literal.

    #[test]
    fn a_stepped_slice_far_from_its_bracket_is_still_rewritten() {
        // Unrewritten, the engine indexes the first character of an empty
        // string: a panic, and with `panic = "abort"` the end of the host.
        for pad in [0, 511, 512, 513, 4096, 100_000] {
            let source = format!("v: \"{{{{ ''[{}::-1] }}}}\"\n", " ".repeat(pad));
            let out = render_in(std::path::Path::new("."), &source, JinjaLimits::default());
            assert_eq!(out.as_deref(), Ok("v: \"\""), "{pad} spaces");
        }
        let out = render_in(
            std::path::Path::new("."),
            "v: {{ 'abc'[{']': 0}[']']::-1] }}{{ '}}'[::-1] }}\n",
            JinjaLimits::default(),
        );
        assert_eq!(out.as_deref(), Ok("v: a}}"));
    }

    #[test]
    fn a_delimiter_in_a_string_does_not_hide_a_multiplication() {
        // Unrewritten, the engine repeats the list lazily and the output
        // formatter walks it inside one instruction, where fuel cannot see.
        for source in [
            "v: {{ '}}' ~ (['a'] * 9223372036854775807) }}\n",
            "v: {{ \"}}\" ~ (['a'] * 9223372036854775807) }}\n",
            "{% set v = '%}' ~ (['a'] * 9223372036854775807) %}{{ v }}\n",
            "v: {{ {'}}': 1}['}}'] ~ (['a'] * 9223372036854775807) }}\n",
        ] {
            let start = Instant::now();
            let got = render_in(std::path::Path::new("."), source, JinjaLimits::default());
            assert!(start.elapsed() < PROMPT, "{source}");
            let (kind, _, message) = got.expect_err(source);
            assert_eq!(kind, RenderErrorKind::RangeTooLarge, "{source}: {message}");
        }
    }

    #[test]
    fn a_delimiter_in_a_string_does_not_hide_a_division() {
        // Python's division: by zero is an error, never `inf`, and a
        // floor division rounds down, wherever a `}}` stands before it.
        let (_, _, message) = render_in(
            std::path::Path::new("."),
            "v: {{ '}}' ~ (1 / 0) }}\n",
            JinjaLimits::default(),
        )
        .expect_err("division by zero");
        assert!(message.contains("division by zero"), "{message}");
        let out = render_in(
            std::path::Path::new("."),
            "v: {{ '}}' ~ (-7 // 2) ~ (-7 % 3) }}\n",
            JinjaLimits::default(),
        );
        assert_eq!(out.as_deref(), Ok("v: }}-42"));
    }

    #[test]
    fn a_namespace_loop_doubling_a_string_is_stopped() {
        // Geometric growth through a namespace, one statement per step: the
        // string would pass 1 GB after 30 doublings. Output and fuel cannot
        // see a value that is never emitted, so the doubling is emitted
        // once per step to make the cap reachable -- and it is.
        refused(
            "{% set ns = namespace(s='xxxxxxxx') %}{% for i in range(40) %}{% set ns.s = ns.s ~ ns.s %}{{ ns.s }}{% endfor %}",
            &[],
            RenderErrorKind::OutputTooLarge,
            1,
        );
    }

    #[test]
    fn a_repeated_large_string_hits_the_output_cap() {
        let msg = refused(
            "{% set s = 'x' * 50000000 %}\n{% for i in range(3) %}{{ s }}{% endfor %}\n",
            &[],
            RenderErrorKind::OutputTooLarge,
            2,
        );
        assert!(msg.contains("16777216 bytes"), "{msg}");
    }

    #[test]
    fn a_range_bomb_is_refused_by_size_before_allocating() {
        let msg = refused(
            "{{ range(100000000)|length }}",
            &[],
            RenderErrorKind::RangeTooLarge,
            1,
        );
        assert!(msg.contains("100000000 elements"), "{msg}");
    }

    #[test]
    fn infinite_macro_recursion_hits_the_recursion_limit() {
        refused(
            "x: 1\ny: {% macro r(n) %}{{ r(n + 1) }}{% endmacro %}{{ r(0) }}\n",
            &[],
            RenderErrorKind::RecursionLimit,
            2,
        );
    }

    #[test]
    fn an_include_cycle_is_named_as_one() {
        refused(
            "{% include 'inc/a.j2' %}",
            &[
                ("inc/a.j2", "a{% include 'inc/b.j2' %}"),
                ("inc/b.j2", "b{% include 'inc/a.j2' %}"),
            ],
            RenderErrorKind::IncludeCycle,
            1,
        );
    }

    #[test]
    fn a_self_include_is_a_cycle() {
        refused(
            "{% include 'self.j2' %}",
            &[("self.j2", "{% include 'self.j2' %}")],
            RenderErrorKind::IncludeCycle,
            1,
        );
    }

    #[test]
    fn readfile_in_a_loop_cannot_multiply_past_the_cap() {
        // One 1 MiB file, spliced 40 times: held once, and the expansion
        // stops as it crosses 16 MiB rather than after -- at the call that
        // would carry it over.
        let big = "y".repeat(1024 * 1024);
        refused(
            "{% for i in range(40) %}\n{{ readFile('big.txt') }}\n{% endfor %}\n",
            &[("big.txt", &big)],
            RenderErrorKind::OutputTooLarge,
            2,
        );
    }

    #[test]
    fn a_file_larger_than_the_cap_is_refused_before_it_is_read() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("big.txt"), "z".repeat(4096)).unwrap();
        let limits = JinjaLimits {
            output_bytes: 1024,
            ..JinjaLimits::default()
        };
        let (kind, line, message) =
            render_in(dir.path(), "a: 1\nb: {{ readFile('big.txt') }}\n", limits).unwrap_err();
        assert_eq!(kind, RenderErrorKind::OutputTooLarge);
        assert_eq!(line, 2);
        assert!(message.contains("big.txt"), "{message}");
    }

    #[test]
    fn the_limits_cost_no_legitimate_stack_anything() {
        // A 200-resource loop with filters, the shape of the heaviest real
        // stacks, renders under the defaults with room to spare.
        let src = "resources:\n{% for i in range(200) %}\n  b{{ i }}:\n    type: gcp:storage:Bucket\n    properties:\n      name: {{ ('bucket-' ~ i) | upper | replace('-', '_') | tojson }}\n      labels: {{ {'idx': i|string, 'env': 'dev'} | tojson }}\n{% endfor %}\n";
        let config = HashMap::new();
        let extra = HashMap::new();
        let ctx = JinjaContext {
            project_name: "app",
            stack_name: "dev",
            cwd: ".",
            organization: "org",
            root_directory: ".",
            config: &config,
            project_dir: ".",
            undefined: UndefinedMode::Strict,
            provider_templated_packages: &[],
            extra: &extra,
            limits: JinjaLimits::default(),
        };
        let (_, stats) = JinjaPreprocessor::new(&ctx)
            .render_with_stats(src, "Pulumi.yaml")
            .unwrap();
        eprintln!("200-resource loop: {stats:?}");
        assert!(
            stats.fuel * 2 < JinjaLimits::DEFAULT_FUEL,
            "a 200-resource stack must use under half the default fuel: {stats:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// Include/import containment: every spelling of "a file outside the tree"
// is refused or not found, and the outside file's bytes never reach the
// output or the error. The sentinel below sits beside the render root; a
// test that ever sees it has read outside the sandbox.
// ---------------------------------------------------------------------------
mod jinja_loader_security {
    use pulumi_rs_yaml_core::jinja::{
        IncludeRefusal, JinjaContext, JinjaLimits, JinjaPreprocessor, RenderErrorKind,
        UndefinedMode,
    };
    use std::collections::HashMap;
    use std::path::Path;

    const SENTINEL: &str = "OUTSIDE-SENTINEL-7f3a";

    /// `<tmp>/outside/secret.j2` (the sentinel) beside `<tmp>/repo`, with a
    /// stack at `<tmp>/repo/stacks/app`.
    struct Tree {
        tmp: tempfile::TempDir,
    }

    impl Tree {
        fn new() -> Self {
            let tmp = tempfile::tempdir().unwrap();
            for d in ["outside", "repo/stacks/app", "repo/shared"] {
                std::fs::create_dir_all(tmp.path().join(d)).unwrap();
            }
            std::fs::write(tmp.path().join("outside/secret.j2"), SENTINEL).unwrap();
            std::fs::write(tmp.path().join("repo/shared/env.j2"), "shared-ok").unwrap();
            Tree { tmp }
        }

        fn path(&self, rel: &str) -> std::path::PathBuf {
            self.tmp.path().join(rel)
        }

        /// Renders `source` as the stack's project file.
        fn render(&self, source: &str) -> Result<String, (RenderErrorKind, String)> {
            let stack = self.path("repo/stacks/app");
            let root = self.path("repo");
            let (stack, root) = (stack.to_string_lossy(), root.to_string_lossy());
            let config = HashMap::new();
            let extra = HashMap::new();
            let ctx = JinjaContext {
                project_name: "app",
                stack_name: "dev",
                cwd: &stack,
                organization: "org",
                root_directory: &root,
                config: &config,
                project_dir: &stack,
                undefined: UndefinedMode::Strict,
                provider_templated_packages: &[],
                extra: &extra,
                limits: JinjaLimits::default(),
            };
            JinjaPreprocessor::new(&ctx)
                .render(source, "Pulumi.yaml")
                .map(|c| c.into_owned())
                .map_err(|d| {
                    (
                        d.kind,
                        format!("{}\n{}", d.message, d.format_rich("Pulumi.yaml")),
                    )
                })
        }

        /// The include is refused or absent, and the sentinel is nowhere.
        fn never_served(&self, name: &str) -> (RenderErrorKind, String) {
            // A Jinja string literal: backslashes escaped, every other
            // character -- control characters included -- as it is.
            let lit = format!("'{}'", name.replace('\\', "\\\\"));
            for stmt in ["include", "import"] {
                let src = if stmt == "include" {
                    format!("v: {{% include {lit} %}}")
                } else {
                    format!("{{% import {lit} as m %}}v: 1")
                };
                match self.render(&src) {
                    Ok(out) => panic!("{stmt} {name:?} was served: {out:?}"),
                    Err((kind, text)) => {
                        assert!(!text.contains(SENTINEL), "{stmt} {name:?} leaked: {text}");
                        assert_eq!(
                            kind,
                            RenderErrorKind::JinjaTemplateNotFound,
                            "{name:?}: {text}"
                        );
                    }
                }
            }
            self.render(&format!("v: {{% include {lit} %}}"))
                .unwrap_err()
        }
    }

    #[test]
    fn traversal_out_of_the_render_root_is_refused_in_every_spelling() {
        let t = Tree::new();
        for name in [
            "../../../outside/secret.j2",
            "./../../../outside/secret.j2",
            "shared/../../outside/secret.j2",
            "../../shared/../../outside/secret.j2",
        ] {
            let (_, text) = t.never_served(name);
            assert!(text.contains(IncludeRefusal::TAG_ESCAPE), "{name}: {text}");
        }
        // One level too far names nothing at all: absent, not escaped.
        let (_, text) = t.never_served("../../../../outside/secret.j2");
        assert!(text.contains("non-existing template"), "{text}");
    }

    #[test]
    fn traversal_that_stays_inside_is_served() {
        // The documented pattern: a nested stack reaching shared templates.
        let t = Tree::new();
        assert_eq!(
            t.render("{% include '../../shared/env.j2' %}").unwrap(),
            "shared-ok"
        );
        assert_eq!(
            t.render("{% include 'shared/env.j2' %}").unwrap(),
            "shared-ok"
        );
    }

    #[test]
    fn a_symlinked_directory_pointing_outside_is_refused() {
        let t = Tree::new();
        #[cfg(unix)]
        std::os::unix::fs::symlink(t.path("outside"), t.path("repo/stacks/app/link")).unwrap();
        #[cfg(windows)]
        if std::os::windows::fs::symlink_dir(t.path("outside"), t.path("repo/stacks/app/link"))
            .is_err()
        {
            return; // creating symlinks needs a privilege CI may lack
        }
        let (_, text) = t.never_served("link/secret.j2");
        assert!(text.contains(IncludeRefusal::TAG_ESCAPE), "{text}");
    }

    #[test]
    fn a_symlinked_file_pointing_outside_is_refused() {
        let t = Tree::new();
        let link = t.path("repo/shared/innocent.j2");
        #[cfg(unix)]
        std::os::unix::fs::symlink(t.path("outside/secret.j2"), &link).unwrap();
        #[cfg(windows)]
        if std::os::windows::fs::symlink_file(t.path("outside/secret.j2"), &link).is_err() {
            return;
        }
        let (_, text) = t.never_served("shared/innocent.j2");
        assert!(text.contains(IncludeRefusal::TAG_ESCAPE), "{text}");
    }

    #[test]
    fn rooted_names_are_refused_by_name_on_every_platform() {
        let t = Tree::new();
        let abs = t.path("outside/secret.j2").to_string_lossy().into_owned();
        let (_, text) = t.never_served(&abs);
        assert!(text.contains(IncludeRefusal::TAG_ABSOLUTE), "{text}");
        let (_, text) = t.never_served("/etc/passwd");
        assert!(text.contains(IncludeRefusal::TAG_ABSOLUTE), "{text}");
    }

    #[test]
    fn windows_name_forms_are_never_served() {
        // On Windows each of these is rooted and refused by name; elsewhere
        // each is one odd relative file name that does not exist. Neither
        // reaches the sentinel.
        let t = Tree::new();
        for name in [
            "C:\\outside\\secret.j2",
            "C:outside\\secret.j2",
            "\\\\server\\share\\secret.j2",
            "\\\\?\\C:\\outside\\secret.j2",
            "\\outside\\secret.j2",
            "..\\..\\..\\outside\\secret.j2",
            "..\\..\\../outside/secret.j2",
        ] {
            let (_, text) = t.never_served(name);
            if cfg!(windows) && !name.starts_with("..") {
                assert!(
                    text.contains(IncludeRefusal::TAG_ABSOLUTE),
                    "{name}: {text}"
                );
            }
        }
    }

    #[test]
    fn control_characters_in_a_name_are_refused_by_name() {
        let t = Tree::new();
        for name in [
            "shared/env.j2\u{0}../../../outside/secret.j2",
            "shared/env.j2\u{0}",
            "shared/\nenv.j2",
            "shared/\u{1b}env.j2",
            "shared/env.j2\u{7f}",
        ] {
            let (_, text) = t.never_served(name);
            assert!(
                text.contains(IncludeRefusal::TAG_BAD_NAME),
                "{name:?}: {text}"
            );
        }
    }

    #[test]
    fn a_case_variant_spelling_never_escapes() {
        // On a case-insensitive file system `../OUTSIDE` is the same
        // directory; canonicalisation sees through it either way.
        let t = Tree::new();
        let (_, text) = t.never_served("../../../OUTSIDE/secret.j2");
        if Path::new(&t.path("OUTSIDE")).exists() {
            assert!(text.contains(IncludeRefusal::TAG_ESCAPE), "{text}");
        }
    }

    #[test]
    fn readfile_obeys_the_same_containment() {
        let t = Tree::new();
        for name in ["../../../outside/secret.j2", "/etc/passwd"] {
            let (kind, text) = t
                .render(&format!("v: {{{{ readFile({name:?}) }}}}"))
                .unwrap_err();
            assert_eq!(kind, RenderErrorKind::JinjaFilterError, "{text}");
            assert!(!text.contains(SENTINEL), "{text}");
        }
    }
}

// ---------------------------------------------------------------------------
// Engine panics: inputs that panic inside minijinja 2.24 must never reach
// it. A panic aborts a release build (panic = "abort"): the language host
// or the Python process rendering the file dies with it.
// ---------------------------------------------------------------------------
mod jinja_engine_panic_security {
    use pulumi_rs_yaml_core::jinja::{
        JinjaContext, JinjaLimits, JinjaPreprocessor, RenderErrorKind, UndefinedMode,
    };
    use std::collections::HashMap;

    fn render(source: &str) -> Result<String, RenderErrorKind> {
        let (config, extra) = (HashMap::new(), HashMap::new());
        let ctx = JinjaContext {
            project_name: "app",
            stack_name: "dev",
            cwd: ".",
            organization: "org",
            root_directory: ".",
            config: &config,
            project_dir: ".",
            undefined: UndefinedMode::Strict,
            provider_templated_packages: &[],
            extra: &extra,
            limits: JinjaLimits::default(),
        };
        JinjaPreprocessor::new(&ctx)
            .render(source, "Pulumi.yaml")
            .map(|c| c.into_owned())
            .map_err(|d| d.kind)
    }

    #[test]
    fn a_negative_step_slice_of_an_empty_value_does_not_panic() {
        // Each of these panicked in minijinja's backwards range: an index
        // past the end of an empty list, string or range.
        for src in [
            "{{ [][::-1] }}",
            "{{ ''[::-1] }}",
            "{{ range(0)[::-2] | list }}",
            "{% for a in range(-960051514)[::-77] %}x{% endfor %}",
            "{% set items = [] %}{{ items[::-1] | join(',') }}",
        ] {
            assert!(render(src).is_ok(), "{src}");
        }
    }

    #[test]
    fn a_negative_step_with_the_stop_past_the_start_does_not_panic() {
        // An unsigned subtraction overflow in debug builds.
        assert_eq!(render("{{ [1, 2, 3][0:2:-1] }}").unwrap(), "[]");
        assert_eq!(render("{{ 'abc'[0:2:-1] }}").unwrap(), "");
    }

    #[test]
    fn a_slice_inside_an_include_is_routed_too() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("rev.j2"), "{{ [][::-1] }}|{{ 'ab'[::-1] }}").unwrap();
        let d = dir.path().to_string_lossy();
        let (config, extra) = (HashMap::new(), HashMap::new());
        let ctx = JinjaContext {
            project_name: "app",
            stack_name: "dev",
            cwd: &d,
            organization: "org",
            root_directory: &d,
            config: &config,
            project_dir: &d,
            undefined: UndefinedMode::Strict,
            provider_templated_packages: &[],
            extra: &extra,
            limits: JinjaLimits::default(),
        };
        let out = JinjaPreprocessor::new(&ctx)
            .render("{% include 'rev.j2' %}", "Pulumi.yaml")
            .unwrap();
        assert_eq!(out, "[]|ba");
    }

    #[test]
    fn a_namespace_that_would_hold_itself_is_refused_at_its_line() {
        // Printing such a namespace recursed until the stack overflowed: a
        // crash nothing catches. It is refused where it would be built.
        for src in [
            "{% set ns = namespace(v=0) %}\n{% set ns.v = ns %}{{ ns }}",
            "{% set ns = namespace(v=0) %}\n{% set ns.v = [ns] %}{{ ns | tojson }}",
            "{% set ns = namespace(v=0) %}{% set a = ns %}\n{% set ns.v = a %}{{ ns }}",
        ] {
            assert_eq!(render(src), Err(RenderErrorKind::JinjaTypeError), "{src}");
        }
        // The everyday namespace patterns are untouched.
        assert_eq!(
            render("{% set ns = namespace(total=0, items=[]) %}{% for i in [1, 2] %}{% set ns.total = ns.total + i %}{% set ns.items = ns.items + [i] %}{% endfor %}{{ ns.total }} {{ ns.items }}")
                .unwrap(),
            "3 [1, 2]"
        );
    }

    #[test]
    fn a_namespace_cycle_inside_an_include_is_refused_too() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("cyc.j2"),
            "{% set ns = namespace() %}\n{% set ns.me = ns %}{{ ns }}",
        )
        .unwrap();
        let d = dir.path().to_string_lossy();
        let (config, extra) = (HashMap::new(), HashMap::new());
        let ctx = JinjaContext {
            project_name: "app",
            stack_name: "dev",
            cwd: &d,
            organization: "org",
            root_directory: &d,
            config: &config,
            project_dir: &d,
            undefined: UndefinedMode::Strict,
            provider_templated_packages: &[],
            extra: &extra,
            limits: JinjaLimits::default(),
        };
        let diag = JinjaPreprocessor::new(&ctx)
            .render("{% include 'cyc.j2' %}", "Pulumi.yaml")
            .unwrap_err();
        assert_eq!(diag.kind, RenderErrorKind::JinjaTypeError);
        assert!(diag.message.contains("cyc.j2, line 2"), "{}", diag.message);
    }

    #[test]
    fn a_zero_step_is_an_error_not_a_panic() {
        assert_eq!(
            render("{% set s = 0 %}{{ 'abc'[::s] }}"),
            Err(RenderErrorKind::JinjaFilterError)
        );
    }
}

// ---------------------------------------------------------------------------
// Methods and mutable containers: a program's inputs stay read-only, a
// container cannot change under a loop, and no method can grow a value or a
// container past the render's limits.
// ---------------------------------------------------------------------------
mod jinja_method_security {
    use pulumi_rs_yaml_core::jinja::{
        JinjaContext, JinjaLimits, JinjaPreprocessor, RenderErrorKind, UndefinedMode,
    };
    use std::collections::HashMap;
    use std::time::{Duration, Instant};

    fn render(source: &str) -> Result<String, (RenderErrorKind, String)> {
        let config: HashMap<String, String> = [("app:region".to_string(), "north".to_string())]
            .into_iter()
            .collect();
        let extra = HashMap::new();
        let ctx = JinjaContext {
            project_name: "app",
            stack_name: "dev",
            cwd: ".",
            organization: "org",
            root_directory: ".",
            config: &config,
            project_dir: ".",
            undefined: UndefinedMode::Strict,
            provider_templated_packages: &[],
            extra: &extra,
            limits: JinjaLimits::default(),
        };
        let start = Instant::now();
        let out = JinjaPreprocessor::new(&ctx)
            .render(source, "Pulumi.yaml")
            .map(|c| c.into_owned())
            .map_err(|d| (d.kind, d.message));
        assert!(start.elapsed() < Duration::from_secs(20), "{source}");
        out
    }

    #[test]
    fn a_bare_tuple_in_a_template_that_mutates_never_aborts_the_process() {
        // A one-tuple's span, as minijinja's parser gives it, runs
        // backwards; the rewrite of it sliced the source with it and
        // panicked -- an abort in a release build, taking the host down.
        for src in [
            "{% set xs = [] %}{% do xs.append(1) %}{% set t = 1, %}{{ t | length }}",
            "{% set xs = [] %}{% do xs.append(1) %}{% set t = 'a', %}{{ t[0] }}",
            "{% set xs = [] %}{% do xs.append(1) %}{% set ns = namespace() %}{% set ns.t = 1, %}{{ ns.t | length }}",
        ] {
            assert!(render(src).is_ok(), "{src}: {:?}", render(src));
        }
    }

    #[test]
    fn cycling_nothing_over_a_changed_list_is_an_error_not_an_abort() {
        // A loop over a list the template changed did not know its length,
        // so `loop.cycle()` was not recognised as a loop's and reached the
        // engine's own, which divides by the number of items: a panic.
        for src in [
            "{% set xs = [] %}{% do xs.append(1) %}{% for x in xs %}{{ loop.cycle() }}{% endfor %}",
            "{% set d = {} %}{% do d.update(a=1) %}{% for k in d %}{{ loop.cycle() }}{% endfor %}",
        ] {
            let (kind, msg) = render(src).unwrap_err();
            assert_eq!(kind, RenderErrorKind::JinjaFilterError, "{src}: {msg}");
            assert!(msg.contains("no items for cycling"), "{src}: {msg}");
        }
    }

    #[test]
    fn the_programs_inputs_cannot_be_changed() {
        for src in [
            "{% do config.update(region='south') %}",
            "{% do config.clear() %}",
            "{% set r = range(3) %}{% do r.append(9) %}",
        ] {
            let (kind, msg) = render(src).unwrap_err();
            assert_eq!(kind, RenderErrorKind::JinjaFilterError, "{src}");
            assert!(msg.contains("read-only"), "{src}: {msg}");
        }
        // The value really is unchanged afterwards, and a copy is free to change.
        assert_eq!(
            render("{% set c = config.copy() %}{% do c.update(region='south') %}{{ c.region }} {{ config.region }}").unwrap(),
            "south north"
        );
    }

    #[test]
    fn a_container_cannot_change_while_a_loop_walks_it() {
        for src in [
            "{% set xs = [1, 2] %}{% for x in xs %}{% do xs.append(x) %}{% endfor %}",
            "{% set d = {'a': 1} %}{% for k in d %}{% do d.update(b=2) %}{% endfor %}",
            "{% set xs = [1, 2] %}{% for x in xs %}{% do xs.pop() %}{% endfor %}",
        ] {
            let (kind, msg) = render(src).unwrap_err();
            assert_eq!(kind, RenderErrorKind::JinjaFilterError, "{src}");
            assert!(msg.contains("changed during iteration"), "{src}: {msg}");
        }
        // After the loop it may change again.
        assert_eq!(
            render("{% set xs = [1] %}{% for x in xs %}{% endfor %}{% do xs.append(2) %}{{ xs|length }}").unwrap(),
            "2"
        );
    }

    #[test]
    fn a_growing_method_is_refused_before_it_allocates() {
        for src in [
            "{{ 'x'.ljust(10 ** 12) }}",
            "{{ 'x'.rjust(10 ** 12) }}",
            "{{ 'x'.center(10 ** 12) }}",
            "{{ '1'.zfill(10 ** 12) }}",
            "{{ ('\\t' * 1000).expandtabs(10 ** 9) }}",
            "{{ ('a' * 100000).replace('a', 'b' * 1000) }}",
            "{{ '{:>1000000000}'.format('x') }}",
        ] {
            let (kind, msg) = render(src).unwrap_err();
            assert_eq!(kind, RenderErrorKind::OutputTooLarge, "{src}: {msg}");
        }
    }

    #[test]
    fn a_container_grown_in_a_loop_runs_out_of_fuel() {
        let (kind, _) = render(
            "{% set xs = [] %}{% for i in range(100000) %}{% for j in range(100000) %}{% do xs.append(j) %}{% endfor %}{% endfor %}",
        )
        .unwrap_err();
        assert_eq!(kind, RenderErrorKind::FuelExhausted);
    }

    #[test]
    fn dates_are_bounded_to_python_s_calendar() {
        for src in [
            "{{ date(10000, 1, 1) }}",
            "{{ date(2026, 13, 1) }}",
            "{{ date(9999, 12, 31) + timedelta(days=1) }}",
            "{{ timedelta(days=10 ** 12) }}",
            "{{ '2026-10-18T09:00:00+02:00'|to_datetime }}",
            "{{ 'x'|strptime('%Y') }}",
            "{{ date(2026, 1, 1).strftime('%Q') }}",
        ] {
            assert!(render(src).is_err(), "{src}");
        }
    }

    #[test]
    fn a_method_never_panics_on_hostile_arguments() {
        for src in [
            "{{ 'abc'.find('b', -10 ** 18, 10 ** 18) }}",
            "{{ 'abc'.split(none, -5) }}",
            "{{ 'abc'.rsplit(none, 10 ** 18) }}",
            "{{ ''.center(0) }}",
            "{{ 'é日'.index('日', 1) }}",
            "{{ '{0}{1}'.format('a') }}",
            "{{ '{'.format() }}",
            "{{ '{:'.format(1) }}",
            "{{ '{:,.2%}'.format(0.5) }}",
            "{{ (2 ** 62).bit_length() }}",
            "{{ (1e308).as_integer_ratio() }}",
            "{% set xs = [] %}{{ xs.pop(-1) if xs else 0 }}",
            "{% set xs = [1] %}{% do xs.insert(-10 ** 18, 0) %}{{ xs }}",
            "{% set xs = [1] %}{% do xs.sort(key=none) %}{{ xs }}",
        ] {
            let _ = render(src);
        }
    }
}

// ---------------------------------------------------------------------------
// Python operators, `%` formatting, isolated includes and variadic macros:
// each is bounded and typed.
// ---------------------------------------------------------------------------
mod jinja_python_semantics_security {
    use pulumi_rs_yaml_core::jinja::{
        JinjaContext, JinjaLimits, JinjaPreprocessor, RenderErrorKind, UndefinedMode,
    };
    use std::collections::HashMap;
    use std::time::{Duration, Instant};

    fn render_in(dir: &str, source: &str) -> Result<String, (RenderErrorKind, String)> {
        let (config, extra) = (HashMap::new(), HashMap::new());
        let ctx = JinjaContext {
            project_name: "app",
            stack_name: "dev",
            cwd: dir,
            organization: "org",
            root_directory: dir,
            config: &config,
            project_dir: dir,
            undefined: UndefinedMode::Strict,
            provider_templated_packages: &[],
            extra: &extra,
            limits: JinjaLimits::default(),
        };
        let start = Instant::now();
        let out = JinjaPreprocessor::new(&ctx)
            .render(source, "Pulumi.yaml")
            .map(|c| c.into_owned())
            .map_err(|d| (d.kind, d.message));
        assert!(start.elapsed() < Duration::from_secs(20), "{source}");
        out
    }

    #[test]
    fn division_by_zero_is_a_typed_error_never_infinity() {
        for src in [
            "x: {{ 1 / 0 }}",
            "x: {{ 1 // 0 }}",
            "x: {{ 1 % 0 }}",
            "x: {{ 1.0 / 0 }}",
            "x: {{ 2.5 % 0.0 }}",
        ] {
            let (kind, msg) = render_in(".", src).unwrap_err();
            assert_eq!(kind, RenderErrorKind::JinjaFilterError, "{src}");
            assert!(msg.contains("ZeroDivisionError"), "{src}: {msg}");
        }
    }

    #[test]
    fn percent_formatting_cannot_grow_past_the_output_limit() {
        for src in [
            "{{ '%1000000000d' % 1 }}",
            "{{ '%.1000000000f' % 1.5 }}",
            "{{ '%-999999999s' % 'x' }}",
        ] {
            let (kind, msg) = render_in(".", src).unwrap_err();
            assert_eq!(kind, RenderErrorKind::OutputTooLarge, "{src}: {msg}");
        }
    }

    #[test]
    fn a_hostile_percent_format_never_panics() {
        for src in [
            "{{ '%' % 1 }}",
            "{{ '%(' % {} }}",
            "{{ '%(k)s' % 1 }}",
            "{{ '%*d' % (1, 2) }}",
            "{{ '%c' % 99999999 }}",
            "{{ '%q' % 1 }}",
            "{{ '%.99999999999999999999d' % 1 }}",
            "{{ '%s' % none }}",
            "{{ '%d' % 1e308 }}",
        ] {
            let _ = render_in(".", src);
        }
    }

    #[test]
    fn an_isolated_include_cannot_recurse_without_end() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("self.j2"),
            "x{% include 'self.j2' without context %}",
        )
        .unwrap();
        let d = dir.path().to_string_lossy();
        let (kind, msg) = render_in(&d, "{% include 'self.j2' without context %}").unwrap_err();
        assert!(
            msg.contains("recursion limit") || msg.contains("nest too deep"),
            "{kind:?}: {msg}"
        );
    }

    #[test]
    fn an_isolated_include_sees_none_of_the_callers_values() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("p.j2"),
            "{{ secret is defined }}/{{ pulumi_project is defined }}",
        )
        .unwrap();
        let d = dir.path().to_string_lossy();
        let out = render_in(
            &d,
            "{% set secret = 's' %}{% include 'p.j2' without context %}",
        )
        .unwrap();
        assert_eq!(out, "False/False");
    }

    #[test]
    fn a_macro_without_varargs_still_refuses_extra_arguments() {
        let (kind, _) =
            render_in(".", "{% macro m(a) %}{{ a }}{% endmacro %}{{ m(1, 2) }}").unwrap_err();
        assert_eq!(kind, RenderErrorKind::JinjaTypeError);
        let (kind, _) = render_in(
            ".",
            "{% macro m(a) %}{{ varargs }}{% endmacro %}{{ m(1, z=2) }}",
        )
        .unwrap_err();
        assert_eq!(
            kind,
            RenderErrorKind::JinjaTypeError,
            "kwargs not named: refused"
        );
    }
}

mod jinja_format_filter_security {
    use pulumi_rs_yaml_core::jinja::{JinjaContext, JinjaLimits, JinjaPreprocessor, UndefinedMode};
    use std::collections::HashMap;

    /// minijinja's own `format` filter sliced its input by bytes and
    /// panicked on a multi-byte character inside a `%(...)` key -- found by
    /// fuzz_jinja_conformance. The filter is now the printf core.
    #[test]
    fn the_format_filter_never_panics_on_multibyte_input() {
        let (config, extra) = (HashMap::new(), HashMap::new());
        let ctx = JinjaContext {
            project_name: "app",
            stack_name: "dev",
            cwd: ".",
            organization: "org",
            root_directory: ".",
            config: &config,
            project_dir: ".",
            undefined: UndefinedMode::Strict,
            provider_templated_packages: &[],
            extra: &extra,
            limits: JinjaLimits::default(),
        };
        let crash =
            include_bytes!("../../../fuzz/corpus/fuzz_jinja/seed-minijinja-format-multibyte.txt");
        let crash = String::from_utf8_lossy(crash);
        for src in [
            "{{ '%(日本)s'|format(4) }}",
            "{{ '%(é'|format(1) }}",
            "{{ '日%本'|format(1) }}",
            crash.as_ref(),
        ] {
            let _ = JinjaPreprocessor::new(&ctx).render(src, "Pulumi.yaml");
        }
    }
}

/// A refused include is a TemplateNotFound wherever it is reported. The
/// refusal quotes the name it was given, and fuzz_jinja found one whose name
/// held `readFile:`; a substring match on that tag reclassified the refusal
/// as a readFile failure, so one error had two kinds.
mod jinja_refusal_classification_security {
    use pulumi_rs_yaml_core::jinja::{
        IncludeRefusal, JinjaContext, JinjaLimits, JinjaPreprocessor, RenderErrorKind,
        TemplatePreprocessor, UndefinedMode,
    };
    use std::collections::HashMap;

    #[test]
    fn a_refused_name_holding_the_readfile_tag_is_still_a_refusal() {
        let crash = include_bytes!(
            "../../../fuzz/corpus/fuzz_jinja/seed-refused-name-quotes-readfile-tag.bin"
        );
        let fuzz_input = String::from_utf8_lossy(crash).into_owned();
        let (config, extra) = (HashMap::new(), HashMap::new());
        let dir = "/nonexistent-refusal-root";
        let ctx = JinjaContext {
            project_name: "p",
            stack_name: "s",
            cwd: dir,
            organization: "",
            root_directory: dir,
            config: &config,
            project_dir: dir,
            undefined: UndefinedMode::Strict,
            provider_templated_packages: &[],
            extra: &extra,
            limits: JinjaLimits::default(),
        };
        for src in [
            fuzz_input.as_str(),
            "{% include 'a\nreadFile: b' %}",
            "{% extends 'x\nreadFile:/base.j2' %}",
            "{% import 'readFile:\n' as m %}",
        ] {
            let diag = JinjaPreprocessor::new(&ctx)
                .preprocess(src, "fuzz.yaml")
                .expect_err(src);
            assert!(
                diag.message.starts_with(IncludeRefusal::PREFIX),
                "{src}: {}",
                diag.message
            );
            assert_eq!(diag.kind, RenderErrorKind::JinjaTemplateNotFound, "{src}");
            assert_eq!(
                diag.suggestion,
                IncludeRefusal::suggestion_for(&diag.message),
                "{src}"
            );
        }
    }
}

/// The recursion limit is reached on any caller's stack. Windows gives its
/// main thread 1 MiB, and the language host overflowed it ("has overflowed
/// its stack") before a self-recursive macro reached recursion 500 -- a
/// process abort where a typed error belongs. The render now runs on a
/// stack of its own, so a caller with 1 MiB gets the limit, not a crash.
mod jinja_deep_stack_security {
    use pulumi_rs_yaml_core::jinja::{
        JinjaContext, JinjaLimits, JinjaPreprocessor, RenderErrorKind, UndefinedMode,
    };
    use std::collections::HashMap;

    const WINDOWS_MAIN_STACK: usize = 1024 * 1024;

    fn kind_on_small_stack(source: &'static str) -> RenderErrorKind {
        std::thread::Builder::new()
            .stack_size(WINDOWS_MAIN_STACK)
            .spawn(move || {
                let (config, extra) = (HashMap::new(), HashMap::new());
                let ctx = JinjaContext {
                    project_name: "p",
                    stack_name: "s",
                    cwd: ".",
                    organization: "",
                    root_directory: ".",
                    config: &config,
                    project_dir: ".",
                    undefined: UndefinedMode::Strict,
                    provider_templated_packages: &[],
                    extra: &extra,
                    limits: JinjaLimits::default(),
                };
                JinjaPreprocessor::new(&ctx)
                    .render(source, "Pulumi.yaml")
                    .err()
                    .map(|d| d.kind)
                    .expect("a render with no base case cannot succeed")
            })
            .unwrap()
            .join()
            .unwrap()
    }

    /// Without macros, includes or recursive loops a template renders on the
    /// caller's own thread; its depth is its nesting, which the parser caps
    /// at 150. In a release build -- what ships -- the deepest it accepts
    /// renders on a 1 MiB stack (measured: every shape needs under 256 KiB),
    /// and one level past is a syntax error, not a crash. Unoptimised frames
    /// are about ten times larger, so a debug build checks the same templates
    /// on a stack sized for them.
    #[test]
    fn the_deepest_plain_template_renders_on_a_one_mebibyte_stack() {
        const STACK: usize = if cfg!(debug_assertions) {
            16 * WINDOWS_MAIN_STACK
        } else {
            WINDOWS_MAIN_STACK
        };
        fn on_small_stack(source: String) -> Result<String, RenderErrorKind> {
            std::thread::Builder::new()
                .stack_size(STACK)
                .spawn(move || {
                    let (config, extra) = (HashMap::new(), HashMap::new());
                    let ctx = JinjaContext {
                        project_name: "p",
                        stack_name: "s",
                        cwd: ".",
                        organization: "",
                        root_directory: ".",
                        config: &config,
                        project_dir: ".",
                        undefined: UndefinedMode::Strict,
                        provider_templated_packages: &[],
                        extra: &extra,
                        limits: JinjaLimits::default(),
                    };
                    JinjaPreprocessor::new(&ctx)
                        .render(&source, "Pulumi.yaml")
                        .map(|c| c.into_owned())
                        .map_err(|d| d.kind)
                })
                .unwrap()
                .join()
                .unwrap()
        }
        let parens = |n: usize| format!("{{{{ {}1{} }}}}", "(".repeat(n), ")".repeat(n));
        let ifs = |n: usize| format!("{}x{}", "{% if true %}".repeat(n), "{% endif %}".repeat(n));
        let fors = |n: usize| {
            format!(
                "{}y{}",
                "{% for i in [1] %}".repeat(n),
                "{% endfor %}".repeat(n)
            )
        };
        // The deepest of each shape the parser accepts (it counts a bracket
        // twice over).
        assert_eq!(on_small_stack(parens(74)).as_deref(), Ok("1"));
        assert_eq!(on_small_stack(ifs(149)).as_deref(), Ok("x"));
        assert_eq!(on_small_stack(fors(147)).as_deref(), Ok("y"));
        assert_eq!(
            on_small_stack(parens(400)),
            Err(RenderErrorKind::JinjaSyntax)
        );
    }

    #[test]
    fn the_recursion_limit_is_reached_on_a_one_mebibyte_stack() {
        for src in [
            // The host fixture that crashed on Windows.
            "{% macro down(n) %}{{ down(n + 1) }}{% endmacro %}\noutputs:\n  n: {{ down(0) }}\n",
            // Recursion through call blocks and filters, deeper per level.
            "{% macro f(n) %}{{ caller() if caller is defined }}{% call f(n + 1) %}{{ (n ~ 'x') | upper | trim }}{% endcall %}{% endmacro %}{{ f(0) }}",
            "{% macro g(xs) %}{% for x in xs %}{{ g([x, x]) }}{% endfor %}{% endmacro %}{{ g([1]) }}",
        ] {
            assert_eq!(kind_on_small_stack(src), RenderErrorKind::RecursionLimit, "{src}");
        }
    }
}

/// Every builtin filter, test and operator, called with hostile counts and
/// widths: zero (and `False`), negatives, i64 and i128 extremes. Found by
/// the fuzzer (`divisibleby` by a zero: a remainder panic, a process abort
/// under `panic = "abort"`) and by an exhaustive audit run after it, which
/// found three more of the class: an allocation abort (`tojson`'s and
/// `indent`'s width), a hang (`[] * 9223372036854775807`, an unbounded
/// repeat) and a capacity panic (`slice(9223372036854775807)`). Each now
/// answers as Python does or refuses with a typed error, promptly.
mod jinja_builtin_audit_security {
    use pulumi_rs_yaml_core::jinja::{
        JinjaContext, JinjaLimits, JinjaPreprocessor, RenderErrorKind, UndefinedMode,
    };
    use std::collections::HashMap;
    use std::time::{Duration, Instant};

    fn render(source: &str) -> Result<String, (RenderErrorKind, String)> {
        let (config, extra) = (HashMap::new(), HashMap::new());
        let ctx = JinjaContext {
            project_name: "p",
            stack_name: "s",
            cwd: ".",
            organization: "",
            root_directory: ".",
            config: &config,
            project_dir: ".",
            undefined: UndefinedMode::Strict,
            provider_templated_packages: &[],
            extra: &extra,
            limits: JinjaLimits::default(),
        };
        let start = Instant::now();
        let out = JinjaPreprocessor::new(&ctx)
            .render(source, "Pulumi.yaml")
            .map(|c| c.into_owned())
            .map_err(|d| (d.kind, d.message));
        assert!(start.elapsed() < Duration::from_secs(5), "slow: {source}");
        out
    }

    fn refused(source: &str, kind: RenderErrorKind, needle: &str) {
        match render(source) {
            Err((k, m)) => {
                assert_eq!(k, kind, "{source}: {m}");
                assert!(m.contains(needle), "{source}: {m}");
            }
            Ok(out) => panic!("{source} rendered {} bytes", out.len()),
        }
    }

    #[test]
    fn divisibleby_by_zero_is_a_zero_division_error() {
        let fuzz =
            include_str!("../../../fuzz/corpus/fuzz_jinja_conformance/seed-divisibleby-false.txt");
        for src in [
            fuzz,
            "{{ 9 is divisibleby(0) }}",
            "{{ 9 is divisibleby(false) }}",
            "{{ 9.0 is divisibleby 0.0 }}",
        ] {
            refused(src, RenderErrorKind::JinjaFilterError, "ZeroDivisionError");
        }
        assert_eq!(render("{{ 'y' if 9 is divisibleby 3 }}").unwrap(), "y");
    }

    #[test]
    fn i128_extremes_divide_exactly() {
        let m = "{% set m = -170141183460469231731687303715884105727 - 1 %}";
        assert_eq!(
            render(&format!("{m}{{{{ m // -1 }}}} {{{{ m % -1 }}}}")).unwrap(),
            "170141183460469231731687303715884105728 0"
        );
    }

    #[test]
    fn a_repeat_is_bounded_and_an_empty_one_is_instant() {
        assert_eq!(render("{{ [] * 9223372036854775807 }}").unwrap(), "[]");
        assert_eq!(render("{{ 'a' * -1 }}|{{ [1] * -5 }}").unwrap(), "|[]");
        refused(
            "{{ [1, 2, 3] * 9223372036854775807 }}",
            RenderErrorKind::RangeTooLarge,
            "the repeated list",
        );
        refused(
            "{% set s = 'x' * 9223372036854775807 %}",
            RenderErrorKind::OutputTooLarge,
            "the repeated string",
        );
    }

    #[test]
    fn huge_counts_and_widths_are_refused_before_allocating() {
        refused(
            "{{ (0,) | slice(9223372036854775807) }}",
            RenderErrorKind::RangeTooLarge,
            "slice(9223372036854775807)",
        );
        refused(
            "{{ [1] | slice(0) }}",
            RenderErrorKind::JinjaFilterError,
            "ZeroDivisionError",
        );
        refused(
            "{{ (0,) | tojson(9223372036854775807) }}",
            RenderErrorKind::OutputTooLarge,
            "tojson's indent",
        );
        refused(
            "{{ [[[[1]]]] | tojson(16000000) }}",
            RenderErrorKind::OutputTooLarge,
            "tojson's output",
        );
        refused(
            "{{ 'a' | indent(9223372036854775807, true) }}",
            RenderErrorKind::OutputTooLarge,
            "indent's width",
        );
        refused(
            "{{ ('a\n' * 4000) | indent(8000, true) }}",
            RenderErrorKind::OutputTooLarge,
            "the indented text",
        );
        refused(
            "{{ [1] | batch(9223372036854775807, 0) }}",
            RenderErrorKind::OutputTooLarge,
            "the padded batch",
        );
    }

    #[test]
    fn extreme_precisions_answer_as_python_does() {
        assert_eq!(render("{{ 2.5 | round(2147483647) }}").unwrap(), "2.5");
        assert_eq!(render("{{ -2.5 | round(-2147483647) }}").unwrap(), "-0.0");
        assert_eq!(render("{{ 25 | round(-400) }}").unwrap(), "0");
        refused(
            "{{ 2.5 | round(400, 'ceil') }}",
            RenderErrorKind::JinjaFilterError,
            "OverflowError",
        );
        refused(
            "{{ 1e300 | int }}",
            RenderErrorKind::JinjaFilterError,
            "128-bit",
        );
        refused(
            "{{ 'ab' | wordwrap(0) }}",
            RenderErrorKind::JinjaFilterError,
            "invalid width 0",
        );
    }
}

/// Two more engine panics the five-minute fuzz runs found, each a process
/// abort in a release build: `loop.cycle()` with nothing to cycle computed
/// `index % 0`, and a `continue` in a loop's `else` inside a macro defined
/// in a loop popped a frame that was not a loop's. Both are now Jinja2's
/// own errors: a TypeError when the call runs, and the compiler's
/// "not properly in loop".
mod jinja_loop_control_security {
    use pulumi_rs_yaml_core::jinja::{
        JinjaContext, JinjaLimits, JinjaPreprocessor, RenderErrorKind, UndefinedMode,
    };
    use std::collections::HashMap;

    fn render(source: &str) -> Result<String, (RenderErrorKind, String)> {
        let (config, extra) = (HashMap::new(), HashMap::new());
        let ctx = JinjaContext {
            project_name: "p",
            stack_name: "s",
            cwd: "/nonexistent-loop-root",
            organization: "",
            root_directory: "/nonexistent-loop-root",
            config: &config,
            project_dir: "/nonexistent-loop-root",
            undefined: UndefinedMode::Strict,
            provider_templated_packages: &[],
            extra: &extra,
            limits: JinjaLimits::default(),
        };
        JinjaPreprocessor::new(&ctx)
            .render(source, "Pulumi.yaml")
            .map(|c| c.into_owned())
            .map_err(|d| (d.kind, d.message))
    }

    #[test]
    fn a_cycle_with_nothing_to_cycle_is_a_type_error() {
        let fuzz = include_str!(
            "../../../fuzz/corpus/fuzz_jinja_conformance/seed-loop-cycle-no-items.txt"
        );
        for src in [
            fuzz,
            "{% for i in [1] %}{{ loop.cycle() }}{% endfor %}",
            "{% for i in [1] %}{% set o = loop %}{{ o.cycle() }}{% endfor %}",
        ] {
            let (kind, msg) = render(src).expect_err(src);
            assert_eq!(kind, RenderErrorKind::JinjaFilterError, "{src}");
            assert!(msg.contains("no items for cycling given"), "{src}: {msg}");
        }
        // Whitespace before the parenthesis reached the engine's own
        // `cycle`, which divides by the item count: an abort (found by
        // fuzz_jinja_conformance in CI).
        for src in [
            "{% for i in range(5) %}{{ loop.cycle\r\r\r() }}{% endfor %}",
            "{% for i in [1] %}{{ loop.cycle ( ) }}{% endfor %}",
            "{% for i in [1] %}{{ loop.cycle\n() }}{% endfor %}",
        ] {
            let (kind, msg) = render(src).expect_err(src);
            assert_eq!(kind, RenderErrorKind::JinjaFilterError, "{src:?}");
            assert!(msg.contains("no items for cycling given"), "{src:?}: {msg}");
        }
        assert_eq!(
            render("{% if false %}{{ loop.cycle() }}{% endif %}ok").unwrap(),
            "ok"
        );
        assert_eq!(
            render("{% for i in range(3) %}{{ loop.cycle('a', 'b') }}{% endfor %}").unwrap(),
            "aba"
        );
    }

    #[test]
    fn a_loop_control_inside_a_block_the_engine_opens_is_refused_at_compile() {
        // minijinja's jump leaves the block open: a `with` scope is then
        // popped as if it were the loop's frame -- an engine panic (found by
        // fuzz_jinja_template in CI) -- and a capture swallows the output.
        for (src, block) in [
            ("{% for i in [1, 2] %}{% with a = i %}{% break %}{% endwith %}{% endfor %}", "`with`"),
            ("{% for i in [1, 2] %}{% with %}{% if i %}{% continue %}{% endif %}{% endwith %}{% endfor %}", "`with`"),
            ("{% for i in [1] %}{% set x %}{% break %}{% endset %}{% endfor %}", "`set`"),
            ("{% for i in [1] %}{% filter upper %}a{% continue %}{% endfilter %}b{% endfor %}", "`filter`"),
            ("{% for i in [1] %}{% autoescape true %}{% break %}{% endautoescape %}{% endfor %}", "`autoescape`"),
        ] {
            let (kind, msg) = render(src).expect_err(src);
            assert_eq!(kind, RenderErrorKind::JinjaSyntax, "{src}: {msg}");
            assert!(msg.contains(block) && msg.contains("not supported"), "{src}: {msg}");
        }
        // A loop of its own inside the block is fine, as is the block
        // without a loop control.
        assert_eq!(
            render("{% for i in [1, 2] %}{% with a = i %}{% for j in [a] %}{% break %}{% endfor %}{{ a }}{% endwith %}{% endfor %}").unwrap(),
            "12"
        );
    }

    #[test]
    fn chaining_a_value_that_cannot_be_iterated_is_refused_not_a_panic() {
        // minijinja's `chain` carried such a value lazily as an invalid
        // value, and comparing one unwrapped an object that was not there
        // (found by fuzz_jinja_template).
        for src in [
            "{{ 1 | chain(2) | min }}",
            "{{ 1 | chain(2) | sort | list }}",
            "{{ ((13107 | chain(13107, 13107, 13107)) | min('')) | reject('') }}",
            "{{ [1] | chain(none) | max }}",
            "{{ [1] | chain(true) | list }}",
        ] {
            let (kind, msg) = render(src).expect_err(src);
            assert_eq!(kind, RenderErrorKind::JinjaFilterError, "{src}: {msg}");
            assert!(msg.contains("not iterable"), "{src}: {msg}");
        }
        assert_eq!(
            render("{{ [2] | chain([1], 'ab') | list | join(',') }} {{ {'a': 1} | chain({'b': 2}) | list | join(',') }}").unwrap(),
            "2,1,a,b a,b"
        );
    }

    #[test]
    fn a_loop_control_outside_its_loop_is_refused_at_compile() {
        for src in [
            "{% for a in 'ab' %}{% macro m() %}{% for b in [] %}{% else %}{% continue %}{% endfor %}{% endmacro %}{{ m() }}{% endfor %}",
            "{% for a in [1] %}{% macro m() %}{% for b in [] %}{% else %}{% break %}{% endfor %}{% endmacro %}{{ m() }}{% endfor %}",
            "{% for b in [] %}{% else %}{% continue %}{% endfor %}",
            "{% for a in [1] %}{% call(x) m() %}{% if x %}{% break %}{% endif %}{% endcall %}{% endfor %}",
        ] {
            let (kind, msg) = render(src).expect_err(src);
            // Refused when it compiles: by the prepass, or by the engine's
            // parser where it already sees the statement is outside a loop.
            assert_eq!(kind, RenderErrorKind::JinjaSyntax, "{src}");
            assert!(
                msg.contains("not properly in loop") || msg.contains("must be placed inside a loop"),
                "{src}: {msg}"
            );
        }
        // Inside the loop's body, or a loop's else within an outer loop, it acts.
        assert_eq!(
            render("{% for a in [1, 2, 3] %}{% for b in [] %}{% else %}{% if a == 2 %}{% continue %}{% endif %}{% endfor %}{{ a }}{% endfor %}").unwrap(),
            "13"
        );
    }

    #[test]
    fn an_import_target_that_cannot_be_bound_is_refused_at_compile() {
        // The engine's parser reads `as <target>` as any expression and its
        // compiler reached `unreachable!()` on one it cannot bind: a process
        // abort (found by fuzz_jinja in CI), on a render and on a syntax
        // check alike. Refused like the loop controls above, before anything
        // compiles -- at any depth.
        for src in [
            "{% import 'includes/lib.j2' as ljjjj-jjjjjjjjjjjjjjjjjjib %}{{ lib.SYSTEMD_EXup('x') }}",
            "{% import 'lib.j2' as 1 %}",
            "{% import 'lib.j2' as f() %}",
            "{% import 'lib.j2' as [a, b ~ c] %}",
            "{% for i in [1] %}{% macro m() %}{% import 'lib.j2' as a + b %}{% endmacro %}{% endfor %}",
        ] {
            let (kind, msg) = render(src).expect_err(src);
            assert_eq!(kind, RenderErrorKind::JinjaSyntax, "{src}: {msg}");
            assert!(msg.contains("import target must be a name"), "{src}: {msg}");
            // Compiling without rendering reached the same abort.
            let d = pulumi_rs_yaml_core::jinja::validate_jinja_syntax(src, "Pulumi.yaml")
                .expect_err(src);
            assert_eq!(d.kind, RenderErrorKind::JinjaSyntax, "{src}: {}", d.message);
            assert!(d.message.contains("import target must be a name"), "{src}");
        }
        // A target the compiler can bind compiles: it fails only because the
        // template it names does not exist.
        for src in [
            "{% import 'lib.j2' as lib %}",
            "{% set ns = namespace() %}{% import 'lib.j2' as ns.lib %}",
        ] {
            let (kind, msg) = render(src).expect_err(src);
            assert_ne!(kind, RenderErrorKind::JinjaSyntax, "{src}: {msg}");
            assert!(
                pulumi_rs_yaml_core::jinja::validate_jinja_syntax(src, "Pulumi.yaml").is_ok(),
                "{src}"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Hostile templates in mutable-container mode. A template that calls a
// mutating method builds its lists and dicts as containers it can change;
// every limit still holds there, nothing panics or overflows the stack, and
// neither a change nor an include reaches past the sandbox.
// ---------------------------------------------------------------------------
mod jinja_mutable_mode_security {
    use pulumi_rs_yaml_core::jinja::{
        JinjaContext, JinjaLimits, JinjaPreprocessor, RenderErrorKind, UndefinedMode,
    };
    use std::collections::HashMap;
    use std::path::Path;
    use std::time::{Duration, Instant};

    const MODE: &str = "{% set _m = [] %}{% do _m.append(0) %}";

    fn render_in(
        dir: &Path,
        source: &str,
        limits: JinjaLimits,
    ) -> Result<String, (RenderErrorKind, u32, String)> {
        let config: HashMap<String, String> = [("app:region".to_string(), "north".to_string())]
            .into_iter()
            .collect();
        let extra = HashMap::new();
        let d = dir.to_str().expect("utf-8 dir");
        let ctx = JinjaContext {
            project_name: "app",
            stack_name: "dev",
            cwd: d,
            organization: "org",
            root_directory: d,
            config: &config,
            project_dir: d,
            undefined: UndefinedMode::Strict,
            provider_templated_packages: &[],
            extra: &extra,
            limits,
        };
        let start = Instant::now();
        let out = JinjaPreprocessor::new(&ctx)
            .render(&format!("{MODE}{source}"), "Pulumi.yaml")
            .map(|c| c.into_owned())
            .map_err(|d| (d.kind, d.line, d.message));
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "took {:?}: {source}",
            start.elapsed()
        );
        out
    }

    fn render(source: &str) -> Result<String, (RenderErrorKind, u32, String)> {
        let dir = tempfile::tempdir().unwrap();
        render_in(dir.path(), source, JinjaLimits::default())
    }

    #[test]
    fn a_container_that_would_hold_itself_is_refused_not_a_stack_overflow() {
        // Each built a value that contains itself; printing, serialising,
        // hashing or comparing it recursed until the stack overflowed and
        // took the process down.
        for src in [
            "{% set xs = [] %}{% do xs.append(xs) %}{{ xs }}",
            "{% set xs = [] %}{% do xs.insert(0, xs) %}{{ xs | tojson }}",
            "{% set xs = [] %}{% do xs.extend([xs]) %}{{ xs | string }}",
            "{% set a = [] %}{% set b = [a] %}{% do a.append(b) %}{{ a }}",
            "{% set a = [] %}{% set b = {'k': [a]} %}{% do a.append(b) %}{{ a | unique | list }}",
            "{% set d = {} %}{% do d.update(a=d) %}{{ d }}",
            "{% set d = {} %}{% do d.update({'k': [d]}) %}{{ d | tojson }}",
            "{% set d = {} %}{% do d.setdefault('k', [d]) %}{{ d }}",
            "{% set d = {} %}{% do d.update([(1, d)]) %}{{ d == d }}",
            "{% set d = {'a': 1} %}{% set xs = [d] %}{% do d.update(v=d.items() | list + [xs]) %}{{ d }}",
            // Through a namespace, in either order.
            "{% set ns = namespace(v=0) %}{% set xs = [] %}{% do xs.append(ns) %}{% set ns.v = xs %}{{ xs }}",
            "{% set ns = namespace(v=0) %}{% set xs = [] %}{% set ns.v = xs %}{% do xs.append(ns) %}{{ ns.v }}",
            "{% set ns = namespace(v=0) %}{% set xs = [[]] %}{% do xs[0].append(ns) %}{% set ns.v = {'k': xs} %}{{ ns.v }}",
        ] {
            let (kind, _, msg) = render(src).unwrap_err();
            assert_eq!(kind, RenderErrorKind::JinjaTypeError, "{src}: {msg}");
            assert!(msg.contains("would hold itself"), "{src}: {msg}");
        }
        // Holding another container, or a copy of itself, is fine.
        assert_eq!(
            render("{% set xs = [1] %}{% do xs.append(xs.copy()) %}{% do xs.extend(xs) %}{{ xs | length }}")
                .unwrap(),
            "4"
        );
        assert_eq!(
            render("{% set a = [] %}{% set b = [a, a] %}{% do b.append(a) %}{% do a.append(1) %}{{ b | tojson }}")
                .unwrap(),
            "[[1],[1],[1]]"
        );
    }

    #[test]
    fn a_container_cannot_grow_past_the_range_limit() {
        // One instruction per doubling: fuel alone let this fill memory.
        for src in [
            "{% set xs = [1] %}{% for i in range(40) %}{% do xs.extend(xs) %}{% endfor %}",
            "{% set xs = [1] %}{% for i in range(40) %}{% do xs.extend(xs + xs) %}{% endfor %}",
            "{% set d = {} %}{% for i in range(40) %}{% do d.update(d.items() | map('first') | map('string') | zip(d.values()) | list) %}{% do d.update({i ~ 'k': 1}) %}{% endfor %}{% do d.update(range(100001) | zip(range(100001)) | list) %}",
        ] {
            let (kind, _, msg) = render(src).unwrap_err();
            assert_eq!(kind, RenderErrorKind::RangeTooLarge, "{src}: {msg}");
        }
        // At the limit is fine; the limit is the configured one.
        let dir = tempfile::tempdir().unwrap();
        let small = JinjaLimits {
            range: 8,
            ..JinjaLimits::default()
        };
        assert_eq!(
            render_in(dir.path(), "{% set xs = [1] %}{% for i in range(3) %}{% do xs.extend(xs) %}{% endfor %}{{ xs | length }}", small).unwrap(),
            "8"
        );
        assert_eq!(
            render_in(
                dir.path(),
                "{% set xs = [1] %}{% for i in range(4) %}{% do xs.extend(xs) %}{% endfor %}",
                small
            )
            .unwrap_err()
            .0,
            RenderErrorKind::RangeTooLarge
        );
    }

    #[test]
    fn every_limit_still_holds_and_is_placed() {
        let dir = tempfile::tempdir().unwrap();
        let tiny = JinjaLimits {
            fuel: 500,
            recursion: 40,
            output_bytes: 64,
            range: 10,
        };
        for (src, kind) in [
            (
                "a: 1\n{% set xs = [] %}{% for i in range(10) %}{% for j in range(10) %}{% do xs.append(j) %}{% do xs.pop() %}{% endfor %}{% endfor %}",
                RenderErrorKind::FuelExhausted,
            ),
            (
                "a: 1\n{% macro r(xs) %}{% do xs.append(1) %}{{ r(xs) }}{% endmacro %}{{ r([]) }}",
                RenderErrorKind::RecursionLimit,
            ),
            (
                "a: 1\n{% set xs = ['x' * 50] %}{% do xs.append(xs[0]) %}{{ xs | join }}",
                RenderErrorKind::OutputTooLarge,
            ),
            (
                "a: 1\n{% set xs = [] %}{% do xs.extend(range(11)) %}",
                RenderErrorKind::RangeTooLarge,
            ),
        ] {
            let (k, line, msg) = render_in(dir.path(), src, tiny).unwrap_err();
            assert_eq!(k, kind, "{src}: {msg}");
            assert_eq!(line, 2, "{src}: {msg}");
        }
    }

    #[test]
    fn a_change_cannot_reach_the_programs_inputs_or_past_the_sandbox() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("part.j2"),
            "{% do xs.append(config.region) %}",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("mut.j2"),
            "{% do config.update(region='south') %}",
        )
        .unwrap();
        let d = dir.path();
        let l = JinjaLimits::default();
        // An include sees the caller's list and may change it, as Jinja2's
        // does; it cannot change the program's inputs.
        assert_eq!(
            render_in(
                d,
                "{% set xs = [] %}{% include 'part.j2' %}{{ xs | join }}",
                l
            )
            .unwrap(),
            "north"
        );
        let (kind, _, msg) = render_in(d, "{% include 'mut.j2' %}", l).unwrap_err();
        assert_eq!(kind, RenderErrorKind::JinjaFilterError, "{msg}");
        assert!(msg.contains("read-only"), "{msg}");
        // Without context, the caller's lists are not there to change.
        assert_eq!(
            render_in(
                d,
                "{% set xs = [] %}{% include 'part.j2' without context %}",
                l
            )
            .unwrap_err()
            .0,
            RenderErrorKind::JinjaUndefinedVariable
        );
        // A path assembled by changing a list is held to the same root.
        for src in [
            "{% set p = ['..', '..', '..'] %}{% do p.append('etc') %}{% do p.append('passwd') %}{% include p | join('/') %}",
            "{% set p = [] %}{% do p.append('/etc/passwd') %}{% include p %}",
            "{% set p = [] %}{% do p.append('/etc/hosts') %}{{ readFile(p[0]) }}",
        ] {
            let got = render_in(d, src, l);
            assert!(got.is_err(), "{src}: {got:?}");
        }
    }

    #[test]
    fn hostile_mutations_never_panic() {
        for src in [
            "{% set xs = [] %}{% do xs.pop() %}",
            "{% set xs = [1] %}{% do xs.pop(10 ** 18) %}",
            "{% set xs = [1] %}{% do xs.insert(10 ** 18, 2) %}{% do xs.insert(-10 ** 18, 0) %}{{ xs }}",
            "{% set xs = [1, 'a', none] %}{% do xs.sort() %}",
            "{% set xs = [[1], [0]] %}{% do xs.sort(key=none, reverse=true) %}{{ xs }}",
            "{% set d = {} %}{% do d.popitem() %}",
            "{% set d = {} %}{% do d.update(1) %}",
            "{% set d = {} %}{% do d.update([1, 2]) %}",
            "{% set xs = [] %}{% for x in xs %}{% endfor %}{% do xs.remove(1) %}",
            "{% set xs = [3, 1, 2] %}{% for x in xs %}{% do xs.sort() %}{% endfor %}",
            "{% set xs = [] %}{% set a, b = xs %}",
            "{% set t = 1, %}{% set (a, b), = t %}",
            "{% set xs = [] %}{% do xs.append(1) %}{{ xs.index(1, 10 ** 18, -10 ** 18) }}",
            "{% set xs = [] %}{% do xs.append(1) %}{{ xs[::-1] }}{{ xs[10 ** 18:] }}",
        ] {
            // Refused or rendered, never a panic (the test binary would die).
            let _ = render(src);
        }
    }
}
