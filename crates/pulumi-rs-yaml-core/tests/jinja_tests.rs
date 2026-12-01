// Author: spicyzhug@gmail.com
// Copyright: lituus-io, all rights reserved

//! Integration tests for the Jinja2 template pre-processing module.

use std::borrow::Cow;
use std::collections::HashMap;
use std::fs;

use pulumi_rs_yaml_core::jinja::{
    has_jinja_block_syntax, strip_jinja_blocks, validate_jinja_syntax, validate_rendered_yaml,
    JinjaContext, JinjaPreprocessor, NoopPreprocessor, RenderErrorKind, TemplatePreprocessor,
    UndefinedMode,
};

static EMPTY_EXTRA: std::sync::LazyLock<HashMap<String, String>> =
    std::sync::LazyLock::new(HashMap::new);

fn make_context(config: &HashMap<String, String>) -> JinjaContext<'_> {
    JinjaContext {
        project_name: "test-project",
        stack_name: "dev",
        cwd: "/tmp/test",
        organization: "my-org",
        root_directory: "/home/user/project",
        config,
        project_dir: "/home/user/project",
        undefined: UndefinedMode::Strict,
        provider_templated_packages: &[],
        extra: &EMPTY_EXTRA,
        limits: pulumi_rs_yaml_core::jinja::JinjaLimits::default(),
    }
}

// ============================================================================
// NoopPreprocessor tests
// ============================================================================

#[test]
fn test_noop_preprocessor_zero_copy() {
    let source = "name: test\nruntime: yaml\n";
    let preprocessor = NoopPreprocessor;
    let result = preprocessor.preprocess(source, "Pulumi.yaml").unwrap();
    // NoopPreprocessor returns exact &str reference (pointer equality)
    assert!(std::ptr::eq(result, source));
}

// ============================================================================
// JinjaPreprocessor passthrough tests
// ============================================================================

#[test]
fn test_no_jinja_passthrough() {
    let source = "name: test\nruntime: yaml\nresources:\n  bucket:\n    type: aws:s3:Bucket\n";
    let config = HashMap::new();
    let ctx = make_context(&config);
    let preprocessor = JinjaPreprocessor::new(&ctx);
    let result = preprocessor.preprocess(source, "Pulumi.yaml").unwrap();
    // Should return Cow::Borrowed (no allocation) for plain YAML
    assert!(matches!(result, Cow::Borrowed(_)));
    assert_eq!(result.as_ref(), source);
}

// ============================================================================
// Jinja rendering tests
// ============================================================================

#[test]
fn test_jinja_variable_substitution() {
    let source = "name: {{ pulumi_project }}\nruntime: yaml\n";
    let config = HashMap::new();
    let ctx = make_context(&config);
    let preprocessor = JinjaPreprocessor::new(&ctx);
    let result = preprocessor.preprocess(source, "Pulumi.yaml").unwrap();
    assert!(result.contains("name: test-project"));
}

#[test]
fn test_jinja_for_loop_resources() {
    let source = r#"name: test
runtime: yaml
resources:
{% for i in range(3) %}
  bucket{{ i }}:
    type: aws:s3:Bucket
    properties:
      bucketName: "bucket-{{ i }}"
{% endfor %}
"#;
    let config = HashMap::new();
    let ctx = make_context(&config);
    let preprocessor = JinjaPreprocessor::new(&ctx);
    let result = preprocessor.preprocess(source, "Pulumi.yaml").unwrap();
    assert!(result.contains("bucket0:"));
    assert!(result.contains("bucket1:"));
    assert!(result.contains("bucket2:"));
    assert!(result.contains("bucket-0"));
    assert!(result.contains("bucket-1"));
    assert!(result.contains("bucket-2"));
}

#[test]
fn test_jinja_conditional() {
    let source = r#"name: test
runtime: yaml
resources:
{% if pulumi_stack == "dev" %}
  devBucket:
    type: aws:s3:Bucket
{% endif %}
"#;
    let config = HashMap::new();
    let ctx = make_context(&config);
    let preprocessor = JinjaPreprocessor::new(&ctx);
    let result = preprocessor.preprocess(source, "Pulumi.yaml").unwrap();
    assert!(result.contains("devBucket:"));
}

#[test]
fn test_jinja_with_pulumi_interp() {
    // Jinja {{ }} and Pulumi ${} coexist without conflict
    let source = r#"name: {{ pulumi_project }}
runtime: yaml
config:
  greeting:
    type: string
    default: hello
outputs:
  result: ${greeting}
"#;
    let config = HashMap::new();
    let ctx = make_context(&config);
    let preprocessor = JinjaPreprocessor::new(&ctx);
    let result = preprocessor.preprocess(source, "Pulumi.yaml").unwrap();
    // Jinja should have rendered the name
    assert!(result.contains("name: test-project"));
    // Pulumi interpolation should be preserved
    assert!(result.contains("${greeting}"));
}

#[test]
fn test_jinja_config_vars() {
    let mut config = HashMap::new();
    config.insert("test:region".to_string(), "us-west-2".to_string());
    let ctx = make_context(&config);
    let preprocessor = JinjaPreprocessor::new(&ctx);
    let source = "region: {{ config.region }}\n";
    let result = preprocessor.preprocess(source, "Pulumi.yaml").unwrap();
    assert!(result.contains("region: us-west-2"), "got: {}", result);
}

// ============================================================================
// Error tests
// ============================================================================

#[test]
fn test_jinja_error_has_line_number() {
    let source = "line1\n{% invalid syntax %}\nline3\n";
    let config = HashMap::new();
    let ctx = make_context(&config);
    let preprocessor = JinjaPreprocessor::new(&ctx);
    let err = preprocessor.preprocess(source, "Pulumi.yaml").unwrap_err();
    assert!(err.line > 0, "error should have a line number");
    assert_eq!(err.kind, RenderErrorKind::JinjaSyntax);
}

#[test]
fn test_jinja_error_has_suggestion() {
    let source = "name: {{ undefined_variable }}\n";
    let config = HashMap::new();
    let ctx = make_context(&config);
    let preprocessor = JinjaPreprocessor::new(&ctx);
    let err = preprocessor.preprocess(source, "Pulumi.yaml").unwrap_err();
    assert_eq!(err.kind, RenderErrorKind::JinjaUndefinedVariable);
    assert!(
        err.suggestion.is_some(),
        "undefined variable should have suggestion"
    );
}

#[test]
fn test_jinja_error_has_source_context() {
    let source = "line1: ok\nname: {{ undefined_var }}\nline3: ok\n";
    let config = HashMap::new();
    let ctx = make_context(&config);
    let preprocessor = JinjaPreprocessor::new(&ctx);
    let err = preprocessor.preprocess(source, "Pulumi.yaml").unwrap_err();
    // source_line should be a zero-copy slice of the original source
    assert!(!err.source_line.is_empty());
    assert!(
        err.source_line.contains("undefined_var"),
        "source line should contain the failing expression, got: {}",
        err.source_line
    );
}

// ============================================================================
// Post-render YAML validation tests
// ============================================================================

#[test]
fn test_yaml_validation_error() {
    let rendered = "name: test\n  invalid: indentation\n";
    let original = rendered;
    let result = validate_rendered_yaml(rendered, original, "Pulumi.yaml");
    assert!(result.is_err());
    let diag = result.unwrap_err();
    assert!(matches!(
        diag.kind,
        RenderErrorKind::YamlSyntax | RenderErrorKind::YamlIndentation
    ));
}

#[test]
fn test_yaml_validation_suggestion() {
    // "mapping values are not allowed" scenario
    let rendered = "key:value\n";
    let original = rendered;
    let _result = validate_rendered_yaml(rendered, original, "Pulumi.yaml");
    // This may or may not trigger depending on serde_yaml's parsing;
    // serde_yaml might accept "key:value" as a plain string.
    // Test the positive case: valid YAML passes validation
    let valid = "name: test\nruntime: yaml\n";
    assert!(validate_rendered_yaml(valid, valid, "Pulumi.yaml").is_ok());
}

// ============================================================================
// Filter tests
// ============================================================================

/// `to_json` once rendered an empty string for a value it could not
/// serialise: `data: ''`, a broken template that parsed. Like `tojson`, it
/// now says so.
#[test]
fn test_jinja_to_json_refuses_what_it_cannot_serialise() {
    let config = HashMap::new();
    let ctx = make_context(&config);
    let preprocessor = JinjaPreprocessor::new(&ctx);
    for filter in ["to_json", "tojson"] {
        for probe in ["{(1, 2): 3}", "{[1]: 2}", "{none: 1}"] {
            let source = format!("data: '{{{{ {probe} | {filter} }}}}'\n");
            let err = preprocessor
                .preprocess(&source, "Pulumi.yaml")
                .expect_err(&source);
            assert!(
                err.message
                    .contains("could not serialise value: key must be a string"),
                "{source}: {}",
                err.message
            );
        }
        // What serialises is written as before.
        let source = format!("data: '{{{{ {{1.5: [1, 'a']}} | {filter} }}}}'\n");
        let out = preprocessor.preprocess(&source, "Pulumi.yaml").unwrap();
        assert_eq!(out, "data: '{\"1.5\":[1,\"a\"]}'");
    }
    // YAML has a spelling for every key, so `to_yaml` still serves them.
    let out = preprocessor
        .preprocess("data: '{{ {none: 1} | to_yaml }}'\n", "Pulumi.yaml")
        .unwrap();
    assert_eq!(out, "data: 'null: 1\n'");
}

#[test]
fn test_jinja_filter_to_json() {
    let source = "data: '{{ pulumi_project | to_json }}'\n";
    let config = HashMap::new();
    let ctx = make_context(&config);
    let preprocessor = JinjaPreprocessor::new(&ctx);
    let result = preprocessor.preprocess(source, "Pulumi.yaml").unwrap();
    assert!(
        result.contains("\"test-project\""),
        "to_json should produce JSON string, got: {}",
        result
    );
}

#[test]
fn test_jinja_filter_base64() {
    let source = "encoded: '{{ \"hello\" | base64_encode }}'\ndecoded: '{{ \"aGVsbG8=\" | base64_decode }}'\n";
    let config = HashMap::new();
    let ctx = make_context(&config);
    let preprocessor = JinjaPreprocessor::new(&ctx);
    let result = preprocessor.preprocess(source, "Pulumi.yaml").unwrap();
    assert!(
        result.contains("aGVsbG8="),
        "base64_encode should produce 'aGVsbG8=', got: {}",
        result
    );
    assert!(
        result.contains("decoded: 'hello'"),
        "base64_decode should produce 'hello', got: {}",
        result
    );
}

// ============================================================================
// Rich error formatting test
// ============================================================================

#[test]
fn test_render_diagnostic_format_rich() {
    let source = "line1\n{% bad %}\nline3\n";
    let config = HashMap::new();
    let ctx = make_context(&config);
    let preprocessor = JinjaPreprocessor::new(&ctx);
    let err = preprocessor.preprocess(source, "Pulumi.yaml").unwrap_err();
    let formatted = err.format_rich("Pulumi.yaml");
    assert!(formatted.contains("Pulumi.yaml"));
    assert!(formatted.contains("error:"));
}

// ============================================================================
// parse_template_with_preprocessor test
// ============================================================================

#[test]
fn test_parse_template_with_noop_preprocessor() {
    use pulumi_rs_yaml_core::jinja::parse_template_with_preprocessor;

    let source = "name: test\nruntime: yaml\n";
    let preprocessor = NoopPreprocessor;
    let (template, diags) = parse_template_with_preprocessor(source, &preprocessor, None);
    assert!(!diags.has_errors(), "errors: {}", diags);
    assert_eq!(template.name.as_deref(), Some("test"));
}

#[test]
fn test_parse_template_with_jinja_preprocessor() {
    use pulumi_rs_yaml_core::jinja::parse_template_with_preprocessor;

    let source = "name: {{ pulumi_project }}\nruntime: yaml\n";
    let config = HashMap::new();
    let ctx = make_context(&config);
    let preprocessor = JinjaPreprocessor::new(&ctx);
    let (template, diags) = parse_template_with_preprocessor(source, &preprocessor, None);
    assert!(!diags.has_errors(), "errors: {}", diags);
    assert_eq!(template.name.as_deref(), Some("test-project"));
}

// ============================================================================
// Full pipeline tests (Jinja + evaluator)
// ============================================================================

#[test]
fn test_jinja_full_pipeline_with_evaluator() {
    use pulumi_rs_yaml_core::ast::parse::parse_template;
    use pulumi_rs_yaml_core::eval::evaluator::Evaluator;
    use pulumi_rs_yaml_core::eval::mock::MockCallback;

    let source = r#"name: {{ pulumi_project }}
runtime: yaml
resources:
{% for i in range(3) %}
  bucket{{ i }}:
    type: aws:s3:Bucket
    properties:
      bucketName: "{{ pulumi_project }}-bucket-{{ i }}"
{% endfor %}
outputs:
  count: 3
"#;

    let config = HashMap::new();
    let ctx = make_context(&config);
    let preprocessor = JinjaPreprocessor::new(&ctx);
    let rendered = preprocessor.preprocess(source, "Pulumi.yaml").unwrap();

    // Parse the rendered YAML
    let (template, diags) = parse_template(rendered.as_ref(), None);
    assert!(!diags.has_errors(), "parse errors: {}", diags);

    // Evaluate with mock
    let template: &'static _ = Box::leak(Box::new(template));
    let eval = Evaluator::with_callback(
        "test-project".to_string(),
        "dev".to_string(),
        "/tmp".to_string(),
        false,
        MockCallback::new(),
    );
    eval.evaluate_template(template, &HashMap::new(), &[]);
    assert!(!eval.has_errors(), "eval errors: {}", eval.diags_display());

    // All 3 buckets should be registered
    let regs = eval.callback().registrations();
    assert_eq!(regs.len(), 3);
    for (i, reg) in regs.iter().enumerate() {
        assert_eq!(
            reg.inputs
                .get("bucketName")
                .and_then(|v| v.as_str().map(|s| s.to_string()))
                .as_deref(),
            Some(format!("test-project-bucket-{}", i).as_str()),
        );
    }
}

#[test]
fn test_jinja_comment_stripped() {
    let source =
        "{# This is a Jinja comment that should be stripped #}\nname: test\nruntime: yaml\n";
    let config = HashMap::new();
    let ctx = make_context(&config);
    let preprocessor = JinjaPreprocessor::new(&ctx);
    let result = preprocessor.preprocess(source, "Pulumi.yaml").unwrap();
    assert!(!result.contains("comment"));
    assert!(result.contains("name: test"));
}

#[test]
fn test_jinja_all_context_variables() {
    let source = r#"proj: {{ pulumi_project }}
stack: {{ pulumi_stack }}
cwd: {{ pulumi_cwd }}
org: {{ pulumi_organization }}
root: {{ pulumi_root_directory }}
"#;
    let config = HashMap::new();
    let ctx = make_context(&config);
    let preprocessor = JinjaPreprocessor::new(&ctx);
    let result = preprocessor.preprocess(source, "Pulumi.yaml").unwrap();
    assert!(result.contains("proj: test-project"), "got: {}", result);
    assert!(result.contains("stack: dev"), "got: {}", result);
    assert!(result.contains("cwd: /tmp/test"), "got: {}", result);
    assert!(result.contains("org: my-org"), "got: {}", result);
    assert!(
        result.contains("root: /home/user/project"),
        "got: {}",
        result
    );
}

#[test]
fn test_jinja_filter_to_yaml() {
    let source = "data: '{{ pulumi_project | to_yaml }}'\n";
    let config = HashMap::new();
    let ctx = make_context(&config);
    let preprocessor = JinjaPreprocessor::new(&ctx);
    let result = preprocessor.preprocess(source, "Pulumi.yaml").unwrap();
    assert!(
        result.contains("test-project"),
        "to_yaml should work, got: {}",
        result
    );
}

#[test]
fn test_parse_template_with_preprocessor_error_path() {
    use pulumi_rs_yaml_core::jinja::parse_template_with_preprocessor;

    let source = "name: {{ undefined_var }}\nruntime: yaml\n";
    let config = HashMap::new();
    let ctx = make_context(&config);
    let preprocessor = JinjaPreprocessor::new(&ctx);
    let (_template, diags) = parse_template_with_preprocessor(source, &preprocessor, None);
    assert!(diags.has_errors(), "should have errors for undefined var");
}

#[test]
fn test_jinja_config_namespace_stripping() {
    let mut config = HashMap::new();
    config.insert("myproject:dbName".to_string(), "mydb".to_string());
    config.insert("myproject:port".to_string(), "5432".to_string());
    config.insert("simpleKey".to_string(), "simpleVal".to_string());
    let ctx = make_context(&config);
    let preprocessor = JinjaPreprocessor::new(&ctx);
    let source = "db: {{ config.dbName }}\nport: {{ config.port }}\nkey: {{ config.simpleKey }}\n";
    let result = preprocessor.preprocess(source, "Pulumi.yaml").unwrap();
    assert!(result.contains("db: mydb"), "got: {}", result);
    assert!(result.contains("port: 5432"), "got: {}", result);
    assert!(result.contains("key: simpleVal"), "got: {}", result);
}

// ============================================================================
// Strip + exec pipeline integration tests
// ============================================================================

#[test]
fn test_strip_then_render_produces_valid_yaml() {
    let source = r#"name: test
runtime: yaml
resources:
{% for i in range(3) %}
  "bucket{{ i }}":
    type: aws:s3:Bucket
    properties:
      name: "test-{{ i }}"
{% endfor %}
outputs:
  result: done
"#;

    // 1. Strip should produce valid YAML (CLI path)
    let stripped = strip_jinja_blocks(source);
    let parsed: Result<serde_yaml::Value, _> = serde_yaml::from_str(&stripped);
    assert!(
        parsed.is_ok(),
        "stripped YAML should parse: {:?}",
        parsed.err()
    );

    // 2. Full render should also produce valid YAML (language host path)
    let config = HashMap::new();
    let ctx = make_context(&config);
    let preprocessor = JinjaPreprocessor::new(&ctx);
    let rendered = preprocessor.preprocess(source, "Pulumi.yaml").unwrap();
    let parsed: Result<serde_yaml::Value, _> = serde_yaml::from_str(rendered.as_ref());
    assert!(
        parsed.is_ok(),
        "rendered YAML should parse: {:?}",
        parsed.err()
    );
}

#[test]
fn test_full_pipeline_with_jinja_source_env() {
    // Simulate the exec flow end-to-end (without actual process spawning)
    let original = r#"name: test-project
runtime: yaml
resources:
{% for i in range(2) %}
  bucket{{ i }}:
    type: aws:s3:Bucket
    properties:
      name: "{{ pulumi_project }}-{{ i }}"
{% endfor %}
outputs:
  result: ${bucket0.id}
"#;

    // Phase 1: Syntax validation (exec wrapper)
    assert!(validate_jinja_syntax(original, "Pulumi.yaml").is_ok());

    // Phase 1: Block detection
    assert!(has_jinja_block_syntax(original));

    // Phase 1: Strip for CLI
    let stripped = strip_jinja_blocks(original);
    assert!(!stripped.contains("{% for"));
    assert!(!stripped.contains("{% endfor"));
    // The stripped YAML should still have expressions and Pulumi interpolations
    assert!(stripped.contains("bucket{{ i }}"));
    assert!(stripped.contains("${bucket0.id}"));

    // Phase 2: Full Jinja render (language host, reads original)
    let config = HashMap::new();
    let ctx = make_context(&config);
    let preprocessor = JinjaPreprocessor::new(&ctx);
    let rendered = preprocessor.preprocess(original, "Pulumi.yaml").unwrap();
    assert!(rendered.contains("bucket0:"), "got:\n{}", rendered);
    assert!(rendered.contains("bucket1:"), "got:\n{}", rendered);
    assert!(rendered.contains("test-project-0"));
    assert!(rendered.contains("test-project-1"));
    // Pulumi interpolation passes through
    assert!(rendered.contains("${bucket0.id}"));
}

#[test]
fn test_jinja_blocks_with_pulumi_interpolation() {
    let source = r#"name: test
runtime: yaml
resources:
{% for i in range(2) %}
  res{{ i }}:
    type: aws:s3:Bucket
    properties:
      name: "bucket-{{ i }}"
{% endfor %}
outputs:
  url0: ${res0.url}
  url1: ${res1.url}
"#;

    // Strip preserves ${} interpolations
    let stripped = strip_jinja_blocks(source);
    assert!(stripped.contains("${res0.url}"));
    assert!(stripped.contains("${res1.url}"));

    // Full render also preserves ${} interpolations
    let config = HashMap::new();
    let ctx = make_context(&config);
    let preprocessor = JinjaPreprocessor::new(&ctx);
    let rendered = preprocessor.preprocess(source, "Pulumi.yaml").unwrap();
    assert!(rendered.contains("${res0.url}"), "got:\n{}", rendered);
    assert!(rendered.contains("${res1.url}"), "got:\n{}", rendered);
    assert!(rendered.contains("res0:"), "got:\n{}", rendered);
    assert!(rendered.contains("res1:"), "got:\n{}", rendered);
}

#[test]
fn test_strip_with_conditional() {
    let source = r#"name: test
runtime: yaml
resources:
{% if pulumi_stack == "dev" %}
  devBucket:
    type: aws:s3:Bucket
{% endif %}
{% if pulumi_stack == "prod" %}
  prodBucket:
    type: aws:s3:Bucket
{% endif %}
"#;

    let stripped = strip_jinja_blocks(source);
    // Both resources should be visible in stripped form (CLI sees all possible types)
    assert!(stripped.contains("devBucket:"));
    assert!(stripped.contains("prodBucket:"));
    assert!(!stripped.contains("{% if"));
    assert!(!stripped.contains("{% endif"));
}

#[test]
fn test_validate_syntax_catches_unclosed_block() {
    let source = r#"name: test
runtime: yaml
resources:
{% for i in range(3) %}
  "bucket{{ i }}":
    type: aws:s3:Bucket
"#;
    // Missing {% endfor %} — should fail syntax validation
    let result = validate_jinja_syntax(source, "Pulumi.yaml");
    assert!(result.is_err(), "unclosed for block should be caught");
}

#[test]
fn test_no_block_syntax_skips_stripping() {
    let source = r#"name: "{{ pulumi_project }}"
runtime: yaml
resources:
  myBucket:
    type: aws:s3:Bucket
    properties:
      name: "{{ pulumi_project }}-bucket"
outputs:
  result: ${myBucket.url}
"#;
    // No {% %} blocks — has_jinja_block_syntax should return false
    assert!(!has_jinja_block_syntax(source));

    // Strip is a no-op
    let stripped = strip_jinja_blocks(source);
    assert_eq!(stripped, source);
}

// ============================================================================
// Exec pipeline edge cases
// ============================================================================

#[test]
fn test_nested_for_and_if_blocks() {
    let source = r#"name: test
runtime: yaml
resources:
{% for i in range(3) %}
{% if i > 0 %}
  res{{ i }}:
    type: aws:s3:Bucket
    properties:
      name: "bucket-{{ i }}"
{% endif %}
{% endfor %}
"#;

    // Syntax validation passes
    assert!(validate_jinja_syntax(source, "Pulumi.yaml").is_ok());

    // Strip removes all {% %} lines
    let stripped = strip_jinja_blocks(source);
    assert!(!stripped.contains("{%"));

    // Render produces only res1 and res2 (i > 0)
    let config = HashMap::new();
    let ctx = make_context(&config);
    let preprocessor = JinjaPreprocessor::new(&ctx);
    let rendered = preprocessor.preprocess(source, "Pulumi.yaml").unwrap();
    assert!(
        !rendered.contains("res0:"),
        "i=0 should be filtered out, got:\n{}",
        rendered
    );
    assert!(rendered.contains("res1:"), "got:\n{}", rendered);
    assert!(rendered.contains("res2:"), "got:\n{}", rendered);
}

#[test]
fn test_strip_preserves_indentation() {
    let source = "name: test\nruntime: yaml\nresources:\n{% for i in range(1) %}\n  bucket:\n    type: aws:s3:Bucket\n    properties:\n      name: test\n{% endfor %}\n";
    let stripped = strip_jinja_blocks(source);
    // Verify indentation is preserved exactly
    assert!(
        stripped.contains("  bucket:\n    type: aws:s3:Bucket\n    properties:\n      name: test")
    );
}

#[test]
fn test_strip_empty_template() {
    let source = "";
    assert!(!has_jinja_block_syntax(source));
    let stripped = strip_jinja_blocks(source);
    assert_eq!(stripped, "");
}

#[test]
fn test_strip_only_blocks() {
    let source = "{% for i in range(3) %}\n{% endfor %}\n";
    let stripped = strip_jinja_blocks(source);
    assert_eq!(stripped, "\n", "should be empty line with trailing newline");
}

#[test]
fn test_exec_pipeline_with_config_in_context() {
    let source = r#"name: test
runtime: yaml
config:
  gcp:project:
    value: my-project
resources:
{% for env in ["dev", "staging"] %}
  "bucket-{{ env }}":
    type: gcp:storage:Bucket
    properties:
      name: "{{ config.project }}-{{ env }}"
{% endfor %}
"#;

    // Validate syntax
    assert!(validate_jinja_syntax(source, "Pulumi.yaml").is_ok());

    // Strip for CLI
    let stripped = strip_jinja_blocks(source);
    let parsed: Result<serde_yaml::Value, _> = serde_yaml::from_str(&stripped);
    assert!(parsed.is_ok(), "stripped should parse: {:?}", parsed.err());

    // Render with context (simulating Run RPC)
    let mut config = HashMap::new();
    config.insert("gcp:project".to_string(), "my-project".to_string());
    let ctx = make_context(&config);
    let preprocessor = JinjaPreprocessor::new(&ctx);
    let rendered = preprocessor.preprocess(source, "Pulumi.yaml").unwrap();
    assert!(
        rendered.contains("bucket-dev"),
        "should contain bucket-dev, got:\n{}",
        rendered
    );
    assert!(
        rendered.contains("bucket-staging"),
        "should contain bucket-staging, got:\n{}",
        rendered
    );
    assert!(
        rendered.contains("my-project-dev"),
        "should contain rendered config value, got:\n{}",
        rendered
    );
    assert!(
        rendered.contains("my-project-staging"),
        "should contain rendered config value, got:\n{}",
        rendered
    );
}

#[test]
fn test_exec_pipeline_full_evaluator_with_blocks() {
    use pulumi_rs_yaml_core::ast::parse::parse_template;
    use pulumi_rs_yaml_core::eval::evaluator::Evaluator;
    use pulumi_rs_yaml_core::eval::mock::MockCallback;

    // Simulate the full exec pipeline: strip → CLI parses → render → evaluate
    let original = r#"name: exec-test
runtime: yaml
resources:
{% for i in range(3) %}
  bucket{{ i }}:
    type: aws:s3:Bucket
    properties:
      bucketName: "{{ pulumi_project }}-{{ i }}"
{% endfor %}
outputs:
  count: 3
"#;

    // Phase 1: Strip for CLI validation
    let stripped = strip_jinja_blocks(original);
    let parsed: Result<serde_yaml::Value, _> = serde_yaml::from_str(&stripped);
    assert!(parsed.is_ok(), "stripped should parse");

    // Phase 2: Render original (what the language host does)
    let config = HashMap::new();
    let ctx = JinjaContext {
        project_name: "exec-test",
        stack_name: "dev",
        cwd: "/tmp",
        organization: "my-org",
        root_directory: "/tmp",
        config: &config,
        project_dir: "/tmp",
        undefined: UndefinedMode::Strict,
        provider_templated_packages: &[],
        extra: &HashMap::new(),
        limits: pulumi_rs_yaml_core::jinja::JinjaLimits::default(),
    };
    let preprocessor = JinjaPreprocessor::new(&ctx);
    let rendered = preprocessor.preprocess(original, "Pulumi.yaml").unwrap();

    // Phase 3: Parse rendered YAML
    let (template, diags) = parse_template(rendered.as_ref(), None);
    assert!(!diags.has_errors(), "parse errors: {}", diags);

    // Phase 4: Evaluate with mock
    let template: &'static _ = Box::leak(Box::new(template));
    let eval = Evaluator::with_callback(
        "exec-test".to_string(),
        "dev".to_string(),
        "/tmp".to_string(),
        false,
        MockCallback::new(),
    );
    eval.evaluate_template(template, &HashMap::new(), &[]);
    assert!(!eval.has_errors(), "eval errors: {}", eval.diags_display());

    // Verify all 3 buckets registered
    let regs = eval.callback().registrations();
    assert_eq!(regs.len(), 3, "expected 3 bucket registrations");
    for (i, reg) in regs.iter().enumerate() {
        assert_eq!(
            reg.inputs
                .get("bucketName")
                .and_then(|v| v.as_str().map(|s| s.to_string()))
                .as_deref(),
            Some(format!("exec-test-{}", i).as_str()),
        );
    }
}

#[test]
fn test_validate_syntax_error_has_rich_info() {
    let source = "{% for i in range(3) %}\n  {{ i }}\n";
    let result = validate_jinja_syntax(source, "Pulumi.yaml");
    assert!(result.is_err());
    let diag = result.unwrap_err();
    let formatted = diag.format_rich("Pulumi.yaml");
    assert!(formatted.contains("Pulumi.yaml"), "should contain filename");
    assert!(formatted.contains("error:"), "should contain 'error:'");
}

// ============================================================================
// Single-line {% set %} integration tests
// ============================================================================

#[test]
fn test_single_line_set_full_pipeline() {
    use pulumi_rs_yaml_core::ast::parse::parse_template;
    use pulumi_rs_yaml_core::eval::evaluator::Evaluator;
    use pulumi_rs_yaml_core::eval::mock::MockCallback;

    let source = r#"{% set prefix = "myapp" %}
name: test
runtime: yaml
resources:
  bucket:
    type: aws:s3:Bucket
    properties:
      bucketName: "{{ prefix }}-data"
outputs:
  name: ${bucket.id}
"#;

    // Strip removes the {% set %} line
    let stripped = strip_jinja_blocks(source);
    assert!(!stripped.contains("{% set"));
    let parsed: Result<serde_yaml::Value, _> = serde_yaml::from_str(&stripped);
    assert!(parsed.is_ok(), "stripped should parse: {:?}", parsed.err());

    // Full render resolves the set variable
    let config = HashMap::new();
    let ctx = make_context(&config);
    let preprocessor = JinjaPreprocessor::new(&ctx);
    let rendered = preprocessor.preprocess(source, "Pulumi.yaml").unwrap();
    assert!(
        rendered.contains("myapp-data"),
        "set variable should be resolved, got:\n{}",
        rendered
    );

    // Parse and evaluate
    let (template, diags) = parse_template(rendered.as_ref(), None);
    assert!(!diags.has_errors(), "parse errors: {}", diags);
    let template: &'static _ = Box::leak(Box::new(template));
    let eval = Evaluator::with_callback(
        "test-project".to_string(),
        "dev".to_string(),
        "/tmp".to_string(),
        false,
        MockCallback::new(),
    );
    eval.evaluate_template(template, &HashMap::new(), &[]);
    assert!(!eval.has_errors(), "eval errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert_eq!(regs.len(), 1);
    assert_eq!(
        regs[0]
            .inputs
            .get("bucketName")
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .as_deref(),
        Some("myapp-data"),
    );
}

#[test]
fn test_single_line_set_per_file_scope() {
    // Variables set in one file's Jinja scope should not leak to another
    let source_a = "{% set prefix = \"file-a\" %}\nname: {{ prefix }}\nruntime: yaml\n";
    let source_b =
        "resources:\n  bucket:\n    type: aws:s3:Bucket\n    properties:\n      name: default\n";

    let config = HashMap::new();
    let ctx = make_context(&config);
    let preprocessor = JinjaPreprocessor::new(&ctx);

    let rendered_a = preprocessor.preprocess(source_a, "Pulumi.yaml").unwrap();
    assert!(
        rendered_a.contains("name: file-a"),
        "file A should resolve set var"
    );

    let rendered_b = preprocessor
        .preprocess(source_b, "Pulumi.storage.yaml")
        .unwrap();
    // File B should not have "prefix" in scope
    assert!(
        !rendered_b.contains("file-a"),
        "file B should NOT see file A's set variable"
    );
    assert!(
        rendered_b.contains("name: default"),
        "file B should be unchanged"
    );
}

// ============================================================================
// readFile() tests
// ============================================================================

fn make_readfile_context<'a>(
    dir: &'a tempfile::TempDir,
    config: &'a HashMap<String, String>,
) -> JinjaContext<'a> {
    // We leak the string so it lives long enough; tests are short-lived
    let project_dir: &'static str =
        Box::leak(dir.path().to_str().unwrap().to_string().into_boxed_str());
    JinjaContext {
        project_name: "test-project",
        stack_name: "dev",
        cwd: project_dir,
        organization: "my-org",
        root_directory: project_dir,
        config,
        project_dir,
        undefined: UndefinedMode::Strict,
        provider_templated_packages: &[],
        extra: &EMPTY_EXTRA,
        limits: pulumi_rs_yaml_core::jinja::JinjaLimits::default(),
    }
}

fn make_temp_dir(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (name, content) in files {
        let path = dir.path().join(name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&path, content).unwrap();
    }
    dir
}

#[test]
fn test_readfile_standalone_auto_indent_json() {
    let json_content = "[\n  {\"id\": 1}\n]";
    let dir = make_temp_dir(&[("s.json", json_content)]);
    let config = HashMap::new();
    let ctx = make_readfile_context(&dir, &config);
    let preprocessor = JinjaPreprocessor::new(&ctx);

    let source = "name: test\nruntime: yaml\nresources:\n  r:\n    type: test:R\n    properties:\n      schema: |\n        {{ readFile(\"s.json\") }}\n";
    let result = preprocessor.preprocess(source, "Pulumi.yaml").unwrap();

    // Each line of JSON should have 8-space indent
    assert!(result.contains("        ["), "got:\n{}", result);
    assert!(result.contains("          {\"id\": 1}"), "got:\n{}", result);
    assert!(result.contains("        ]"), "got:\n{}", result);
}

#[test]
fn test_readfile_standalone_auto_indent_yaml() {
    let yaml_content = "key: value\nnested:\n  x: 1";
    let dir = make_temp_dir(&[("cfg.yaml", yaml_content)]);
    let config = HashMap::new();
    let ctx = make_readfile_context(&dir, &config);
    let preprocessor = JinjaPreprocessor::new(&ctx);

    let source = "name: test\nruntime: yaml\nresources:\n  r:\n    type: test:R\n    properties:\n      config: |\n        {{ readFile(\"cfg.yaml\") }}\n";
    let result = preprocessor.preprocess(source, "Pulumi.yaml").unwrap();

    assert!(result.contains("        key: value"), "got:\n{}", result);
    assert!(result.contains("        nested:"), "got:\n{}", result);
    assert!(result.contains("          x: 1"), "got:\n{}", result);
}

#[test]
fn test_readfile_inline_single_line() {
    let dir = make_temp_dir(&[("v.txt", "1.2.3")]);
    let config = HashMap::new();
    let ctx = make_readfile_context(&dir, &config);
    let preprocessor = JinjaPreprocessor::new(&ctx);

    let source = "version: {{ readFile(\"v.txt\") }}\n";
    let result = preprocessor.preprocess(source, "Pulumi.yaml").unwrap();
    assert!(result.contains("version: 1.2.3"), "got:\n{}", result);
}

#[test]
fn test_readfile_inline_multi_line() {
    let dir = make_temp_dir(&[("m.txt", "line1\nline2")]);
    let config = HashMap::new();
    let ctx = make_readfile_context(&dir, &config);
    let preprocessor = JinjaPreprocessor::new(&ctx);

    let source = "data: {{ readFile(\"m.txt\") }}\n";
    let result = preprocessor.preprocess(source, "Pulumi.yaml").unwrap();
    // Inline: raw replacement, no auto-indent
    assert!(result.contains("data: line1"), "got:\n{}", result);
    assert!(result.contains("line2"), "got:\n{}", result);
}

#[test]
fn test_readfile_empty_file() {
    let dir = make_temp_dir(&[("empty.txt", "")]);
    let config = HashMap::new();
    let ctx = make_readfile_context(&dir, &config);
    let preprocessor = JinjaPreprocessor::new(&ctx);

    let source = "data: {{ readFile(\"empty.txt\") }}\n";
    let result = preprocessor.preprocess(source, "Pulumi.yaml").unwrap();
    assert!(result.contains("data: "), "got:\n{}", result);
}

#[test]
fn test_readfile_file_not_found_error() {
    let dir = make_temp_dir(&[]);
    let config = HashMap::new();
    let ctx = make_readfile_context(&dir, &config);
    let preprocessor = JinjaPreprocessor::new(&ctx);

    let source = "data: {{ readFile(\"missing.txt\") }}\n";
    let result = preprocessor.preprocess(source, "Pulumi.yaml");
    assert!(result.is_err());
    let diag = result.unwrap_err();
    assert!(
        diag.message.contains("readFile: failed to resolve")
            || diag.message.contains("readFile: failed to read"),
        "got: {}",
        diag.message
    );
    assert_eq!(diag.kind, RenderErrorKind::JinjaFilterError);
    assert!(diag.suggestion.is_some());
    assert!(diag.suggestion.unwrap().contains("project directory"));
}

#[cfg(unix)] // Windows backslashes in paths are misinterpreted as Jinja escape sequences
#[test]
fn test_readfile_absolute_path() {
    // Security fix: absolute paths are now rejected
    let dir = make_temp_dir(&[("abs.txt", "absolute content")]);
    let abs_path = dir.path().join("abs.txt");
    let config = HashMap::new();
    let ctx = make_readfile_context(&dir, &config);
    let preprocessor = JinjaPreprocessor::new(&ctx);

    let source = format!("data: {{{{ readFile(\"{}\") }}}}\n", abs_path.display());
    let result = preprocessor.preprocess(&source, "Pulumi.yaml");
    assert!(result.is_err(), "absolute paths should be rejected");
    let err = result.unwrap_err();
    assert!(
        err.message.contains("absolute paths are not allowed"),
        "got: {}",
        err.message
    );
}

#[test]
fn test_readfile_relative_to_project_dir() {
    let dir = make_temp_dir(&[("sub/f.txt", "nested content")]);
    let config = HashMap::new();
    let ctx = make_readfile_context(&dir, &config);
    let preprocessor = JinjaPreprocessor::new(&ctx);

    let source = "data: {{ readFile(\"sub/f.txt\") }}\n";
    let result = preprocessor.preprocess(source, "Pulumi.yaml").unwrap();
    assert!(result.contains("data: nested content"), "got:\n{}", result);
}

#[test]
fn test_readfile_no_jinja_fast_path() {
    let config = HashMap::new();
    let dir = make_temp_dir(&[]);
    let ctx = make_readfile_context(&dir, &config);
    let preprocessor = JinjaPreprocessor::new(&ctx);

    let source = "name: test\nruntime: yaml\n";
    let result = preprocessor.preprocess(source, "Pulumi.yaml").unwrap();
    assert!(matches!(result, Cow::Borrowed(_)));
}

#[test]
fn test_readfile_in_for_loop() {
    let dir = make_temp_dir(&[("a.txt", "alpha"), ("b.txt", "beta")]);
    let config = HashMap::new();
    let ctx = make_readfile_context(&dir, &config);
    let preprocessor = JinjaPreprocessor::new(&ctx);

    let source = r#"name: test
runtime: yaml
resources:
{% for f in ["a.txt", "b.txt"] %}
  res{{ loop.index }}:
    type: test:R
    properties:
      data: {{ readFile(f) }}
{% endfor %}
"#;
    let result = preprocessor.preprocess(source, "Pulumi.yaml").unwrap();
    assert!(result.contains("alpha"), "got:\n{}", result);
    assert!(result.contains("beta"), "got:\n{}", result);
}

#[test]
fn test_readfile_in_if_conditional() {
    let dir = make_temp_dir(&[("f.txt", "conditionally included")]);
    let config = HashMap::new();
    let ctx = make_readfile_context(&dir, &config);
    let preprocessor = JinjaPreprocessor::new(&ctx);

    let source =
        "name: test\nruntime: yaml\n{% if true %}\ndata: {{ readFile(\"f.txt\") }}\n{% endif %}\n";
    let result = preprocessor.preprocess(source, "Pulumi.yaml").unwrap();
    assert!(
        result.contains("conditionally included"),
        "got:\n{}",
        result
    );
}

#[test]
fn test_readfile_stored_in_set_variable() {
    let dir = make_temp_dir(&[("f.txt", "set content")]);
    let config = HashMap::new();
    let ctx = make_readfile_context(&dir, &config);
    let preprocessor = JinjaPreprocessor::new(&ctx);

    let source = "{% set s = readFile(\"f.txt\") %}\ndata: {{ s }}\n";
    let result = preprocessor.preprocess(source, "Pulumi.yaml").unwrap();
    assert!(result.contains("set content"), "got:\n{}", result);
}

#[test]
fn test_readfile_with_jinja_filter_chain() {
    let dir = make_temp_dir(&[("f.txt", "hello")]);
    let config = HashMap::new();
    let ctx = make_readfile_context(&dir, &config);
    let preprocessor = JinjaPreprocessor::new(&ctx);

    let source = "data: {{ readFile(\"f.txt\") | upper }}\n";
    let result = preprocessor.preprocess(source, "Pulumi.yaml").unwrap();
    // The marker is what gets uppercased, which won't work as expected.
    // But the filter is applied to the marker string, not the content.
    // This is a known limitation — filters on readFile work on the marker.
    // For now, just verify no crash occurs.
    assert!(result.contains("data: "), "got:\n{}", result);
}

#[test]
fn test_readfile_with_pulumi_interpolation() {
    let dir = make_temp_dir(&[("f.txt", "file content")]);
    let config = HashMap::new();
    let ctx = make_readfile_context(&dir, &config);
    let preprocessor = JinjaPreprocessor::new(&ctx);

    let source = "data: {{ readFile(\"f.txt\") }}\nref: ${resource.id}\n";
    let result = preprocessor.preprocess(source, "Pulumi.yaml").unwrap();
    assert!(result.contains("file content"), "got:\n{}", result);
    assert!(result.contains("${resource.id}"), "got:\n{}", result);
}

#[test]
fn test_readfile_alongside_jinja_vars() {
    let dir = make_temp_dir(&[("f.txt", "included")]);
    let config = HashMap::new();
    let ctx = make_readfile_context(&dir, &config);
    let preprocessor = JinjaPreprocessor::new(&ctx);

    let source = "name: {{ pulumi_project }}\ndata: {{ readFile(\"f.txt\") }}\n";
    let result = preprocessor.preprocess(source, "Pulumi.yaml").unwrap();
    assert!(result.contains("name: test-project"), "got:\n{}", result);
    assert!(result.contains("data: included"), "got:\n{}", result);
}

#[test]
fn test_readfile_no_args_error() {
    let dir = make_temp_dir(&[]);
    let config = HashMap::new();
    let ctx = make_readfile_context(&dir, &config);
    let preprocessor = JinjaPreprocessor::new(&ctx);

    let source = "data: {{ readFile() }}\n";
    let result = preprocessor.preprocess(source, "Pulumi.yaml");
    assert!(result.is_err(), "readFile() with no args should error");
}

#[test]
fn test_readfile_full_pipeline_with_evaluator() {
    use pulumi_rs_yaml_core::ast::parse::parse_template;
    use pulumi_rs_yaml_core::eval::evaluator::Evaluator;
    use pulumi_rs_yaml_core::eval::mock::MockCallback;

    let json_content = "{\n  \"type\": \"object\",\n  \"properties\": {\n    \"name\": {\"type\": \"string\"}\n  }\n}";
    let dir = make_temp_dir(&[("schema.json", json_content)]);
    let config = HashMap::new();
    let ctx = make_readfile_context(&dir, &config);
    let preprocessor = JinjaPreprocessor::new(&ctx);

    let source = r#"name: test-project
runtime: yaml
resources:
  myResource:
    type: test:Resource
    properties:
      schema: |
        {{ readFile("schema.json") }}
outputs:
  done: ok
"#;

    let rendered = preprocessor.preprocess(source, "Pulumi.yaml").unwrap();

    // Verify the rendered output is valid YAML
    assert!(
        validate_rendered_yaml(rendered.as_ref(), source, "Pulumi.yaml").is_ok(),
        "rendered should be valid YAML:\n{}",
        rendered
    );

    // Parse the rendered YAML
    let (template, diags) = parse_template(rendered.as_ref(), None);
    assert!(!diags.has_errors(), "parse errors: {}", diags);

    // Evaluate with mock
    let template: &'static _ = Box::leak(Box::new(template));
    let eval = Evaluator::with_callback(
        "test-project".to_string(),
        "dev".to_string(),
        "/tmp".to_string(),
        false,
        MockCallback::new(),
    );
    eval.evaluate_template(template, &HashMap::new(), &[]);
    assert!(!eval.has_errors(), "eval errors: {}", eval.diags_display());

    // Verify the resource was registered and has schema content
    let regs = eval.callback().registrations();
    assert_eq!(regs.len(), 1);
    let schema_val = regs[0]
        .inputs
        .get("schema")
        .expect("should have schema property");
    let schema_str = schema_val.as_str().expect("schema should be a string");
    assert!(
        schema_str.contains("\"type\": \"object\""),
        "schema should contain JSON content, got: {}",
        schema_str
    );
    assert!(
        schema_str.contains("\"name\""),
        "schema should contain nested properties, got: {}",
        schema_str
    );
}

// ============================================================================
// Passthrough mode — extract_root_identifier tests
// ============================================================================

use pulumi_rs_yaml_core::jinja::{
    classify_expression, extract_root_identifier, pre_escape_for_passthrough, ExprClassification,
};

#[test]
fn test_extract_root_config_dot_access() {
    let (ident, is_fn) = extract_root_identifier("config.gcpProject").unwrap();
    assert_eq!(ident, "config");
    assert!(!is_fn);
}

#[test]
fn test_extract_root_config_function_call() {
    let (ident, is_fn) = extract_root_identifier("config(materialized='view')").unwrap();
    assert_eq!(ident, "config");
    assert!(is_fn);
}

#[test]
fn test_extract_root_ref_function() {
    let (ident, is_fn) = extract_root_identifier("ref('orders')").unwrap();
    assert_eq!(ident, "ref");
    assert!(is_fn);
}

#[test]
fn test_extract_root_source_function() {
    let (ident, is_fn) = extract_root_identifier("source('raw', 'orders')").unwrap();
    assert_eq!(ident, "source");
    assert!(is_fn);
}

#[test]
fn test_extract_root_bare_variable() {
    let (ident, is_fn) = extract_root_identifier("amount_cents").unwrap();
    assert_eq!(ident, "amount_cents");
    assert!(!is_fn);
}

#[test]
fn test_extract_root_with_filter() {
    let (ident, is_fn) = extract_root_identifier("config.region | upper").unwrap();
    assert_eq!(ident, "config");
    assert!(!is_fn);
}

#[test]
fn test_extract_root_readfile() {
    let (ident, is_fn) = extract_root_identifier("readFile('f.sql')").unwrap();
    assert_eq!(ident, "readFile");
    assert!(is_fn);
}

#[test]
fn test_extract_root_empty() {
    assert!(extract_root_identifier("").is_none());
}

#[test]
fn test_extract_root_string_literal() {
    assert!(extract_root_identifier("\"literal\"").is_none());
}

#[test]
fn test_extract_root_whitespace_trim() {
    let (ident, is_fn) = extract_root_identifier("  config.key  ").unwrap();
    assert_eq!(ident, "config");
    assert!(!is_fn);
}

// ============================================================================
// Passthrough mode — classify_expression tests
// ============================================================================

#[test]
fn test_classify_unknown_root_passthrough() {
    assert_eq!(
        classify_expression(" ref('model') "),
        ExprClassification::Passthrough
    );
}

#[test]
fn test_classify_known_root_evaluate() {
    assert_eq!(
        classify_expression(" config.region "),
        ExprClassification::Evaluate
    );
}

#[test]
fn test_classify_dict_as_function_passthrough() {
    // config used as function call = dbt's config(), not Pulumi's config.key
    assert_eq!(
        classify_expression(" config(materialized='view') "),
        ExprClassification::Passthrough
    );
}

#[test]
fn test_classify_known_function_evaluate() {
    assert_eq!(
        classify_expression(" readFile('f.sql') "),
        ExprClassification::Evaluate
    );
}

#[test]
fn test_classify_bare_unknown_passthrough() {
    assert_eq!(
        classify_expression(" amount_cents "),
        ExprClassification::Passthrough
    );
}

#[test]
fn test_classify_pulumi_project_evaluate() {
    assert_eq!(
        classify_expression(" pulumi_project "),
        ExprClassification::Evaluate
    );
}

// ============================================================================
// Passthrough mode — pre_escape_for_passthrough tests
// ============================================================================

#[test]
fn test_pre_escape_no_expressions() {
    let source = "name: test\nruntime: yaml\n";
    let result = pre_escape_for_passthrough(source);
    assert!(matches!(result, Cow::Borrowed(_)));
    assert_eq!(result.as_ref(), source);
}

#[test]
fn test_pre_escape_all_known() {
    let source = "name: {{ pulumi_project }}\nregion: {{ config.region }}\n";
    let result = pre_escape_for_passthrough(source);
    // All expressions are known → no escaping needed
    assert!(matches!(result, Cow::Borrowed(_)));
}

#[test]
fn test_pre_escape_unknown_wrapped() {
    let source = "sql: {{ ref('orders') }}\n";
    let result = pre_escape_for_passthrough(source);
    assert!(
        result.contains("{% raw %}{{ ref('orders') }}{% endraw %}"),
        "got: {}",
        result
    );
}

#[test]
fn test_pre_escape_mixed_known_and_unknown() {
    let source = "name: {{ pulumi_project }}\nsql: {{ ref('orders') }}\n";
    let result = pre_escape_for_passthrough(source);
    // pulumi_project should NOT be wrapped
    assert!(result.contains("{{ pulumi_project }}"), "got: {}", result);
    assert!(
        !result.contains("{% raw %}{{ pulumi_project }}"),
        "got: {}",
        result
    );
    // ref should be wrapped
    assert!(
        result.contains("{% raw %}{{ ref('orders') }}{% endraw %}"),
        "got: {}",
        result
    );
}

#[test]
fn test_pre_escape_preserves_comments() {
    let source = "{# a comment #}\ndata: {{ unknown_var }}\n";
    let result = pre_escape_for_passthrough(source);
    // Comments use {# #} not {{ }}, so they pass through
    assert!(result.contains("{# a comment #}"), "got: {}", result);
}

#[test]
fn test_pre_escape_preserves_blocks() {
    let source = "{% for i in range(3) %}\ndata: {{ unknown }}\n{% endfor %}\n";
    let result = pre_escape_for_passthrough(source);
    // Blocks use {% %} not {{ }}, so they pass through
    assert!(
        result.contains("{% for i in range(3) %}"),
        "got: {}",
        result
    );
    assert!(result.contains("{% endfor %}"), "got: {}", result);
}

#[test]
fn test_pre_escape_existing_raw_not_double_wrapped() {
    // If source already has {% raw %}, the inner {{ }} won't be processed
    // by our scanner because {% raw %} blocks are Jinja syntax, not {{ }}
    let source = "data: {% raw %}{{ dbt_thing }}{% endraw %}\n";
    let result = pre_escape_for_passthrough(source);
    // Should be borrowed (no {{ }} expressions outside raw)
    assert!(matches!(result, Cow::Borrowed(_)));
}

// ============================================================================
// Passthrough mode — end-to-end tests
// ============================================================================

#[test]
fn test_passthrough_dbt_template() {
    let source = r#"name: {{ pulumi_project }}
runtime: yaml
resources:
  model:
    type: gcpx:dbt:Model
    properties:
      sql: "SELECT ROUND({{ amount_cents }} / 100, 2) FROM {{ ref('orders') }}"
"#;
    let config = HashMap::new();
    let ctx = JinjaContext {
        project_name: "myproject",
        stack_name: "dev",
        cwd: "/tmp",
        organization: "",
        root_directory: "/tmp",
        config: &config,
        project_dir: "/tmp",
        undefined: UndefinedMode::Passthrough,
        provider_templated_packages: &[],
        extra: &HashMap::new(),
        limits: pulumi_rs_yaml_core::jinja::JinjaLimits::default(),
    };
    let preprocessor = JinjaPreprocessor::new(&ctx);
    let result = preprocessor.preprocess(source, "Pulumi.yaml").unwrap();
    // Pulumi project should be resolved
    assert!(result.contains("name: myproject"), "got:\n{}", result);
    // dbt expressions should pass through literally
    assert!(result.contains("{{ amount_cents }}"), "got:\n{}", result);
    assert!(result.contains("{{ ref('orders') }}"), "got:\n{}", result);
}

#[test]
fn test_passthrough_config_typo_still_errors() {
    // config.gcpProjecT (with typo) should still be evaluated (caught by minijinja)
    let source = "region: {{ config.gcpProjecT }}\n";
    let mut config = HashMap::new();
    config.insert("test:gcpProject".to_string(), "my-project".to_string());
    let ctx = JinjaContext {
        project_name: "test",
        stack_name: "dev",
        cwd: "/tmp",
        organization: "",
        root_directory: "/tmp",
        config: &config,
        project_dir: "/tmp",
        undefined: UndefinedMode::Passthrough,
        provider_templated_packages: &[],
        extra: &HashMap::new(),
        limits: pulumi_rs_yaml_core::jinja::JinjaLimits::default(),
    };
    let preprocessor = JinjaPreprocessor::new(&ctx);
    let result = preprocessor.preprocess(source, "Pulumi.yaml");
    // Should error because config.gcpProjecT is evaluated (config is a known root)
    // and the typo means the attribute doesn't exist
    assert!(
        result.is_err(),
        "config typo should still error in passthrough mode"
    );
}

#[test]
fn test_passthrough_unknown_passes_through() {
    let source = "data: {{ some_unknown_var }}\n";
    let config = HashMap::new();
    let ctx = JinjaContext {
        project_name: "test",
        stack_name: "dev",
        cwd: "/tmp",
        organization: "",
        root_directory: "/tmp",
        config: &config,
        project_dir: "/tmp",
        undefined: UndefinedMode::Passthrough,
        provider_templated_packages: &[],
        extra: &HashMap::new(),
        limits: pulumi_rs_yaml_core::jinja::JinjaLimits::default(),
    };
    let preprocessor = JinjaPreprocessor::new(&ctx);
    let result = preprocessor.preprocess(source, "Pulumi.yaml").unwrap();
    assert!(
        result.contains("{{ some_unknown_var }}"),
        "got:\n{}",
        result
    );
}

#[test]
fn test_passthrough_readfile_still_works() {
    let dir = make_temp_dir(&[("f.sql", "SELECT 1")]);
    let config = HashMap::new();
    let ctx = JinjaContext {
        project_name: "test",
        stack_name: "dev",
        cwd: dir.path().to_str().unwrap(),
        organization: "",
        root_directory: dir.path().to_str().unwrap(),
        config: &config,
        project_dir: dir.path().to_str().unwrap(),
        undefined: UndefinedMode::Passthrough,
        provider_templated_packages: &[],
        extra: &HashMap::new(),
        limits: pulumi_rs_yaml_core::jinja::JinjaLimits::default(),
    };
    let preprocessor = JinjaPreprocessor::new(&ctx);
    let source = "sql: {{ readFile('f.sql') }}\n";
    let result = preprocessor.preprocess(source, "Pulumi.yaml").unwrap();
    assert!(
        result.contains("SELECT 1"),
        "readFile should still work in passthrough mode, got:\n{}",
        result
    );
}

#[test]
fn test_passthrough_for_loop_with_unknown_vars() {
    // for-loop variables defined by {% set %} or {% for %} whose names aren't KNOWN_ROOTS
    // will be treated as passthrough in the pre-escape phase.
    // This is a known limitation (documented in A6).
    // Users should use readFile() or config.* for Pulumi variables.
    let source = "{% for i in range(3) %}\nitem: {{ i }}\n{% endfor %}\n";
    let config = HashMap::new();
    let ctx = JinjaContext {
        project_name: "test",
        stack_name: "dev",
        cwd: "/tmp",
        organization: "",
        root_directory: "/tmp",
        config: &config,
        project_dir: "/tmp",
        undefined: UndefinedMode::Passthrough,
        provider_templated_packages: &[],
        extra: &HashMap::new(),
        limits: pulumi_rs_yaml_core::jinja::JinjaLimits::default(),
    };
    let preprocessor = JinjaPreprocessor::new(&ctx);
    let result = preprocessor.preprocess(source, "Pulumi.yaml").unwrap();
    // `i` is not a known root, so in passthrough mode it gets wrapped in raw
    // which means it passes through literally as {{ i }}
    assert!(
        result.contains("{{ i }}"),
        "for-loop var should pass through in passthrough mode, got:\n{}",
        result
    );
}

#[test]
fn test_strict_mode_unchanged() {
    // In strict mode (default), unknown variables should still error
    let source = "data: {{ unknown_var }}\n";
    let config = HashMap::new();
    let ctx = JinjaContext {
        project_name: "test",
        stack_name: "dev",
        cwd: "/tmp",
        organization: "",
        root_directory: "/tmp",
        config: &config,
        project_dir: "/tmp",
        undefined: UndefinedMode::Strict,
        provider_templated_packages: &[],
        extra: &HashMap::new(),
        limits: pulumi_rs_yaml_core::jinja::JinjaLimits::default(),
    };
    let preprocessor = JinjaPreprocessor::new(&ctx);
    let result = preprocessor.preprocess(source, "Pulumi.yaml");
    assert!(
        result.is_err(),
        "strict mode should error on unknown variables"
    );
}

// ---- Template import/include tests ----

#[test]
fn test_import_local_template() {
    // Create temp dir with a main template that imports a sibling .j2 file
    let dir = tempfile::tempdir().unwrap();
    let main_source = "{% import 'vars.j2' as v %}\nname: {{ v.app_name }}\n";
    std::fs::write(dir.path().join("vars.j2"), "{% set app_name = 'myapp' %}\n").unwrap();

    let project_dir: &'static str =
        Box::leak(dir.path().to_str().unwrap().to_string().into_boxed_str());
    let config = HashMap::new();
    let ctx = JinjaContext {
        project_name: "test",
        stack_name: "dev",
        cwd: project_dir,
        organization: "",
        root_directory: project_dir,
        config: &config,
        project_dir,
        undefined: UndefinedMode::Strict,
        provider_templated_packages: &[],
        extra: &EMPTY_EXTRA,
        limits: pulumi_rs_yaml_core::jinja::JinjaLimits::default(),
    };
    let preprocessor = JinjaPreprocessor::new(&ctx);
    let result = preprocessor.preprocess(main_source, "Pulumi.yaml").unwrap();
    assert!(
        result.contains("name: myapp"),
        "import should resolve vars.j2, got: {}",
        result
    );
}

#[test]
fn test_import_parent_relative_template() {
    // A nested stack layout:
    //   root/environment.j2
    //   root/stacks/bucket1/Pulumi.yaml  (imports ../environment.j2)
    // The '../environment.j2' resolves against root_directory (the project root)
    let root = tempfile::tempdir().unwrap();
    let sub = root.path().join("stacks").join("bucket1");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(
        root.path().join("environment.j2"),
        "{% set location = 'us-east1' %}\n",
    )
    .unwrap();

    let main_source = "{% import '../environment.j2' as env %}\nlocation: {{ env.location }}\n";

    let project_dir: &'static str = Box::leak(sub.to_str().unwrap().to_string().into_boxed_str());
    let root_dir: &'static str =
        Box::leak(root.path().to_str().unwrap().to_string().into_boxed_str());
    let config = HashMap::new();
    let ctx = JinjaContext {
        project_name: "test",
        stack_name: "dev",
        cwd: project_dir,
        organization: "",
        root_directory: root_dir,
        config: &config,
        project_dir,
        undefined: UndefinedMode::Strict,
        provider_templated_packages: &[],
        extra: &EMPTY_EXTRA,
        limits: pulumi_rs_yaml_core::jinja::JinjaLimits::default(),
    };
    let preprocessor = JinjaPreprocessor::new(&ctx);
    let result = preprocessor.preprocess(main_source, "Pulumi.yaml").unwrap();
    assert!(
        result.contains("location: us-east1"),
        "parent-relative import should work, got: {}",
        result
    );
}

#[test]
fn test_import_and_local_import_combined() {
    // Two imports: parent and local
    //   root/environment.j2                  ← ../environment.j2 from stacks/bucket1
    //   root/stacks/bucket1/environment.j2   ← environment.j2 (local)
    let root = tempfile::tempdir().unwrap();
    let sub = root.path().join("stacks").join("bucket1");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(
        root.path().join("environment.j2"),
        "{% set location = 'northamerica-northeast1' %}\n",
    )
    .unwrap();
    std::fs::write(
        sub.join("environment.j2"),
        "{% set bucket_list = [{ \"name\": \"test-bucket\" }] %}\n",
    )
    .unwrap();

    let main_source = "\
{% import '../environment.j2' as environment %}
{% import 'environment.j2' as stack %}
location: {{ environment.location }}
{% for b in stack.bucket_list %}
bucket: {{ b.name }}
{% endfor %}
";

    let project_dir: &'static str = Box::leak(sub.to_str().unwrap().to_string().into_boxed_str());
    let root_dir: &'static str =
        Box::leak(root.path().to_str().unwrap().to_string().into_boxed_str());
    let config = HashMap::new();
    let ctx = JinjaContext {
        project_name: "test",
        stack_name: "dev",
        cwd: project_dir,
        organization: "",
        root_directory: root_dir,
        config: &config,
        project_dir,
        undefined: UndefinedMode::Strict,
        provider_templated_packages: &[],
        extra: &EMPTY_EXTRA,
        limits: pulumi_rs_yaml_core::jinja::JinjaLimits::default(),
    };
    let preprocessor = JinjaPreprocessor::new(&ctx);
    let result = preprocessor.preprocess(main_source, "Pulumi.yaml").unwrap();
    assert!(
        result.contains("location: northamerica-northeast1"),
        "parent import should set location, got: {}",
        result
    );
    assert!(
        result.contains("bucket: test-bucket"),
        "local import should provide bucket_list, got: {}",
        result
    );
}

#[test]
fn test_import_rejects_absolute_path() {
    let dir = tempfile::tempdir().unwrap();
    let abs_template = dir.path().join("secret.j2");
    std::fs::write(&abs_template, "{% set x = 1 %}").unwrap();

    let main_source = format!(
        "{{% import '{}' as s %}}\nval: {{{{ s.x }}}}\n",
        abs_template.display()
    );

    let project_dir: &'static str =
        Box::leak(dir.path().to_str().unwrap().to_string().into_boxed_str());
    let config = HashMap::new();
    let ctx = JinjaContext {
        project_name: "test",
        stack_name: "dev",
        cwd: project_dir,
        organization: "",
        root_directory: project_dir,
        config: &config,
        project_dir,
        undefined: UndefinedMode::Strict,
        provider_templated_packages: &[],
        extra: &EMPTY_EXTRA,
        limits: pulumi_rs_yaml_core::jinja::JinjaLimits::default(),
    };
    let preprocessor = JinjaPreprocessor::new(&ctx);
    let result = preprocessor.preprocess(&main_source, "Pulumi.yaml");
    assert!(result.is_err(), "absolute path import should fail");
}

#[test]
fn test_include_serves_any_text_file_inside_the_root() {
    // The boundary is containment, not the extension: a text file inside
    // the tree is served whatever it is called.
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("secret.txt"), "sensitive data").unwrap();

    let main_source = "{% include 'secret.txt' %}\n";

    let project_dir: &'static str =
        Box::leak(dir.path().to_str().unwrap().to_string().into_boxed_str());
    let config = HashMap::new();
    let ctx = JinjaContext {
        project_name: "test",
        stack_name: "dev",
        cwd: project_dir,
        organization: "",
        root_directory: project_dir,
        config: &config,
        project_dir,
        undefined: UndefinedMode::Strict,
        provider_templated_packages: &[],
        extra: &EMPTY_EXTRA,
        limits: pulumi_rs_yaml_core::jinja::JinjaLimits::default(),
    };
    let preprocessor = JinjaPreprocessor::new(&ctx);
    let result = preprocessor.preprocess(main_source, "Pulumi.yaml");
    assert_eq!(result.unwrap().as_ref(), "sensitive data");
}

#[test]
fn test_a_nested_stack_includes_a_version_file_from_the_repo_root() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("images/app")).unwrap();
    std::fs::write(root.path().join("images/app/VERSION"), "1.2.3\n").unwrap();
    let project = root.path().join("stacks/app/bigquery");
    std::fs::create_dir_all(&project).unwrap();

    let main_source = "{% set v %}{% include '../../../images/app/VERSION' %}{% endset -%}\n\
                       name: app\ntag: {{ v | trim }}\n";

    let project_dir: &'static str =
        Box::leak(project.to_str().unwrap().to_string().into_boxed_str());
    let root_dir: &'static str =
        Box::leak(root.path().to_str().unwrap().to_string().into_boxed_str());
    let config = HashMap::new();
    let ctx = JinjaContext {
        project_name: "test",
        stack_name: "dev",
        cwd: project_dir,
        organization: "",
        root_directory: root_dir,
        config: &config,
        project_dir,
        undefined: UndefinedMode::Strict,
        provider_templated_packages: &[],
        extra: &EMPTY_EXTRA,
        limits: pulumi_rs_yaml_core::jinja::JinjaLimits::default(),
    };
    let out = JinjaPreprocessor::new(&ctx)
        .preprocess(main_source, "Pulumi.yaml")
        .unwrap();
    assert!(out.ends_with("name: app\ntag: 1.2.3"), "{out:?}");
}

#[test]
fn test_root_and_local_environment_imports() {
    // A project root holding environment.j2 beside a nested stack that
    // imports both it and a local one of the same name.
    let root = tempfile::tempdir().unwrap();
    let sub = root.path().join("stacks").join("bucket1");
    std::fs::create_dir_all(&sub).unwrap();

    // Root environment.j2
    std::fs::write(
        root.path().join("environment.j2"),
        r#"{% set location = 'northamerica-northeast1' %}
{% set stack_name = 'cheese-discovery' %}

{% set account_list = [
{
"label": "list_cheese",
"member": "group:data-readers@example.com",
"role": "roles/storage.objectViewer"
}
]
%}
"#,
    )
    .unwrap();

    // Local environment.j2, same basename as the root one
    std::fs::write(
        sub.join("environment.j2"),
        r#"{% set bucket_list = [
{ "project_source": "example-project-pr-000000", "name": "sample-data-export-20260101", }
]%}"#,
    )
    .unwrap();

    // Pulumi.yaml in the nested stack directory
    let main_source = r#"{% import '../environment.j2' as environment %}
{% import 'environment.j2' as stack %}

name: cheese-storage-buckets-1
runtime: yaml

config:
  builder:
    type: string
  project:
    type: string

variables:
  location: {{ environment.location }}

resources:

  {% for b in stack.bucket_list %}
  cheese_bucket_name_{{ b.name }}:
    type: gcp:storage:Bucket
    properties:
      name: {{ b.name }}
      location: ${location}
  {% endfor %}
"#;

    let project_dir: &'static str = Box::leak(sub.to_str().unwrap().to_string().into_boxed_str());
    let root_dir: &'static str =
        Box::leak(root.path().to_str().unwrap().to_string().into_boxed_str());
    let config = HashMap::new();
    let ctx = JinjaContext {
        project_name: "cheese-storage-buckets-1",
        stack_name: "dev",
        cwd: project_dir,
        organization: "",
        root_directory: root_dir,
        config: &config,
        project_dir,
        undefined: UndefinedMode::Strict,
        provider_templated_packages: &[],
        extra: &EMPTY_EXTRA,
        limits: pulumi_rs_yaml_core::jinja::JinjaLimits::default(),
    };
    let preprocessor = JinjaPreprocessor::new(&ctx);
    let result = preprocessor.preprocess(main_source, "Pulumi.yaml").unwrap();
    assert!(
        result.contains("location: northamerica-northeast1"),
        "environment.location should resolve, got:\n{}",
        result
    );
    assert!(
        result.contains("sample-data-export-20260101"),
        "stack.bucket_list should iterate, got:\n{}",
        result
    );
    assert!(
        result.contains("cheese_bucket_name_sample-data-export-20260101"),
        "for loop should generate resource names, got:\n{}",
        result
    );
}

// ============================================================================
// SECURITY: template-loader path containment (LFI / secret exfiltration)
// ============================================================================

#[cfg(test)]
mod loader_security {
    use super::*;

    fn render_in(
        project: &std::path::Path,
        root: &std::path::Path,
        src: &str,
    ) -> Result<String, String> {
        let config = HashMap::new();
        let pd = project.to_str().unwrap();
        let rd = root.to_str().unwrap();
        let ctx = JinjaContext {
            project_name: "p",
            stack_name: "dev",
            cwd: pd,
            organization: "o",
            root_directory: rd,
            config: &config,
            project_dir: pd,
            undefined: UndefinedMode::Strict,
            provider_templated_packages: &[],
            extra: &EMPTY_EXTRA,
            limits: pulumi_rs_yaml_core::jinja::JinjaLimits::default(),
        };
        let pre = JinjaPreprocessor::new(&ctx);
        pre.preprocess(src, "Pulumi.yaml")
            .map(|c| c.into_owned())
            .map_err(|e| format!("{:?}", e))
    }

    fn scratch(tag: &str) -> std::path::PathBuf {
        // Unique per-process, per-tag; canonicalized so containment compares
        // against the real (symlink-resolved) temp root on macOS (/private/…).
        let d = std::env::temp_dir().join(format!("rsyaml_sec_{}_{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d.canonicalize().unwrap()
    }

    #[test]
    fn include_traversal_outside_root_is_blocked() {
        let base = scratch("incl");
        let project = base.join("project");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(base.join("secret.yaml"), "SECRET_XYZ\n").unwrap();
        let src = "name: {% include '../secret.yaml' %}\nruntime: yaml\n";
        let out = render_in(&project, &project, src);
        // Must NOT leak the out-of-tree secret — either an error, or a render
        // that doesn't contain it.
        if let Ok(r) = &out {
            assert!(
                !r.contains("SECRET_XYZ"),
                "LFI: out-of-tree file leaked: {r}"
            );
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn deep_traversal_to_etc_is_blocked() {
        let base = scratch("deep");
        let project = base.join("a").join("b");
        std::fs::create_dir_all(&project).unwrap();
        // A real, readable yaml far outside the tree would be /etc-like; use a
        // planted one at filesystem-ish depth to prove '..' chains can't escape.
        std::fs::write(base.join("outside.yaml"), "OUTSIDE_SECRET\n").unwrap();
        let src = "x: {% include '../../outside.yaml' %}\n";
        let out = render_in(&project, &project, src);
        if let Ok(r) = &out {
            assert!(!r.contains("OUTSIDE_SECRET"), "traversal escaped: {r}");
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn symlink_escape_is_blocked() {
        let base = scratch("sym");
        let project = base.join("project");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(base.join("secret.yaml"), "SYMLINK_SECRET\n").unwrap();
        // A symlink INSIDE the project pointing OUTSIDE it — canonicalize()
        // resolves it, so containment must still reject.
        #[cfg(unix)]
        {
            let link = project.join("link.yaml");
            let _ = std::os::unix::fs::symlink(base.join("secret.yaml"), &link);
            let src = "x: {% include 'link.yaml' %}\n";
            let out = render_in(&project, &project, src);
            if let Ok(r) = &out {
                assert!(!r.contains("SYMLINK_SECRET"), "symlink escaped: {r}");
            }
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn absolute_path_import_is_rejected() {
        let base = scratch("abs");
        let project = base.join("project");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(base.join("secret.yaml"), "ABS_SECRET\n").unwrap();
        let abs = base.join("secret.yaml");
        let src = format!("x: {{% include '{}' %}}\n", abs.display());
        let out = render_in(&project, &project, &src);
        if let Ok(r) = &out {
            assert!(!r.contains("ABS_SECRET"), "absolute path read: {r}");
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn legitimate_in_tree_import_still_works() {
        // The agent-q pattern: a shared environment.j2 at the project root,
        // imported from a nested stack via '../'. Must STILL resolve.
        let base = scratch("ok");
        let child = base.join("storage");
        std::fs::create_dir_all(&child).unwrap();
        std::fs::write(
            base.join("environment.j2"),
            "{% set location = \"northamerica-northeast1\" %}",
        )
        .unwrap();
        let src = "{% import '../environment.j2' as e %}location: {{ e.location }}\n";
        // project_dir = child, root_directory = base (as a wrapper passes it).
        let out = render_in(&child, &base, src).expect("legit import must render");
        assert!(
            out.contains("northamerica-northeast1"),
            "in-tree import broke: {out}"
        );
        let _ = std::fs::remove_dir_all(&base);
    }
}

// ============================================================================
// Jinja2 compatibility: Python-style methods and keyword-argument `indent`
//
// Macro libraries authored for Jinja2 call `vars.items()` and
// `indent(width=2, first=True)`. minijinja exposes an `items` filter and a
// positional-only `indent`, so those templates failed with "unknown method"
// and "cannot convert map to usize" respectively.
// ============================================================================

mod jinja2_compat {
    use super::*;

    fn render(src: &str) -> Result<String, String> {
        let config = HashMap::new();
        let ctx = JinjaContext {
            project_name: "p",
            stack_name: "dev",
            cwd: "/tmp",
            organization: "o",
            root_directory: "/tmp",
            config: &config,
            project_dir: "/tmp",
            undefined: UndefinedMode::Strict,
            provider_templated_packages: &[],
            extra: &EMPTY_EXTRA,
            limits: pulumi_rs_yaml_core::jinja::JinjaLimits::default(),
        };
        let pre = JinjaPreprocessor::new(&ctx);
        pre.preprocess(src, "Pulumi.yaml")
            .map(|c| c.into_owned())
            .map_err(|e| e.to_string())
    }

    #[test]
    fn test_dict_items_method() {
        let src = "{% set v = {'b': 2, 'a': 1} %}\
{% for k, val in v.items() %}{{ k }}={{ val }};{% endfor %}\n";
        let out = render(src).expect("items() must render");
        assert!(out.contains("a=1"), "missing a=1: {out}");
        assert!(out.contains("b=2"), "missing b=2: {out}");
    }

    #[test]
    fn test_dict_keys_and_values_methods() {
        let src = "{% set v = {'a': 1, 'b': 2} %}\
k:{% for k in v.keys() %}{{ k }},{% endfor %} \
v:{% for x in v.values() %}{{ x }},{% endfor %}\n";
        let out = render(src).expect("keys()/values() must render");
        assert!(out.contains("a,"), "keys missing: {out}");
        assert!(out.contains("1,"), "values missing: {out}");
    }

    #[test]
    fn test_dict_get_method_with_and_without_default() {
        let src = "{% set v = {'a': 1} %}\
hit:{{ v.get('a') }} miss:{{ v.get('zz', 'fallback') }}\n";
        let out = render(src).expect("get() must render");
        assert!(out.contains("hit:1"), "get hit failed: {out}");
        assert!(out.contains("miss:fallback"), "get default failed: {out}");
    }

    #[test]
    fn test_unknown_method_still_errors() {
        // The callback must not swallow genuine typos.
        let err = render("{% set v = {'a': 1} %}{{ v.itemz() }}\n")
            .expect_err("unknown method must still fail");
        assert!(
            err.to_lowercase().contains("itemz") || err.to_lowercase().contains("unknown method"),
            "typo should surface as unknown method: {err}"
        );
    }

    #[test]
    fn test_items_filter_still_works() {
        // Templates already ported to minijinja syntax must not regress.
        let src =
            "{% set v = {'a': 1} %}{% for k, val in v | items %}{{ k }}={{ val }}{% endfor %}\n";
        let out = render(src).expect("| items filter must still render");
        assert!(out.contains("a=1"), "items filter broke: {out}");
    }

    #[test]
    fn test_indent_keyword_arguments() {
        let src = "x: |\n{{ \"one\\ntwo\" | indent(width=2, first=True) }}\n";
        let out = render(src).expect("indent kwargs must render");
        assert!(out.contains("  one"), "first line not indented: {out:?}");
        assert!(out.contains("  two"), "later line not indented: {out:?}");
    }

    #[test]
    fn test_indent_positional_unchanged() {
        // Positional form must keep the builtin's exact behaviour: the first
        // line is NOT indented unless explicitly requested.
        let out = render("{{ \"one\\ntwo\" | indent(2) }}\n").expect("positional indent");
        assert!(
            out.starts_with("one"),
            "first line must stay flush: {out:?}"
        );
        assert!(out.contains("\n  two"), "later line must indent: {out:?}");
    }

    #[test]
    fn test_indent_positional_first_true() {
        let out = render("{{ \"one\\ntwo\" | indent(2, true) }}\n").expect("positional first");
        assert!(out.starts_with("  one"), "first line must indent: {out:?}");
    }

    #[test]
    fn test_indent_blank_lines_default_untouched() {
        let out = render("{{ \"one\\n\\ntwo\" | indent(width=2) }}\n").expect("blank default");
        assert!(
            out.contains("\n\n"),
            "blank line must stay unindented by default: {out:?}"
        );
    }

    #[test]
    fn test_indent_rejects_unknown_keyword() {
        let err = render("{{ \"a\" | indent(widht=2) }}\n")
            .expect_err("misspelled kwarg must fail loudly");
        assert!(!err.is_empty(), "expected a diagnostic for unknown kwarg");
    }
}

// ============================================================================
// Mutable-container mode
//
// A template that calls a mutating method (`{% do xs.append(1) %}`) has its
// list and dict literals built as containers it can change. Everything else
// must render exactly as it does without one: the same method arities, the
// same assignment forms.
// ============================================================================

mod mutable_container_mode {
    use super::*;

    const PREAMBLE: &str = "{% set _m = [] %}{% do _m.append(0) %}";

    fn render(src: &str) -> Result<String, String> {
        let config = HashMap::new();
        let ctx = make_context(&config);
        JinjaPreprocessor::new(&ctx)
            .render(src, "t.yaml")
            .map(|c| c.into_owned())
            .map_err(|e| e.message)
    }

    /// Renders `body` with and without the preamble; both must give `want`.
    fn both(body: &str, want: &str) {
        assert_eq!(render(body).as_deref(), Ok(want), "plain: {body}");
        let doubled = format!("{PREAMBLE}{body}");
        assert_eq!(render(&doubled).as_deref(), Ok(want), "mutable: {body}");
    }

    #[test]
    fn list_index_takes_start_and_stop() {
        both("{% set xs = ['a', 'b', 'a'] %}{{ xs.index('a', 1) }}", "2");
        both(
            "{% set xs = ['a', 'b', 'a', 'c'] %}{{ xs.index('a', 1, 3) }}",
            "2",
        );
        both("{% set xs = ['a', 'b', 'a'] %}{{ xs.index('a', -1) }}", "2");
        // The report: an appended list, its index from a start.
        assert_eq!(
            render("{% set xs=['a','b','a'] %}{% do xs.append('c') %}{{ xs.index('a', 1) }}")
                .as_deref(),
            Ok("2")
        );
        let err = render(&format!(
            "{PREAMBLE}{{% set xs = ['a', 'b'] %}}{{{{ xs.index('a', 1) }}}}"
        ))
        .unwrap_err();
        assert!(err.contains("not in list"), "{err}");
    }

    #[test]
    fn every_read_only_method_has_one_arity() {
        both("{% set xs = [1, 2, 1] %}{{ xs.count(1) }}", "2");
        both("{% set xs = [1, 2] %}{{ xs.copy() | length }}", "2");
        both(
            "{% set d = {'a': 1} %}{{ d.get('a') }}{{ d.get('b', 9) }}",
            "19",
        );
        both(
            "{% set d = {'b': 2, 'a': 1} %}{% for k, v in d.items() %}{{ k }}{{ v }}{% endfor %}",
            "a1b2",
        );
        both(
            "{% set d = {'a': 1} %}{{ d.keys() | list }}{{ d.values() | list }}",
            "[\"a\"][1]",
        );
        both("{% set d = {'a': 1} %}{{ d.copy() | length }}", "1");
        for (src, needle) in [
            ("{% set xs = [1] %}{{ xs.count(1, 2) }}", "at most 1"),
            ("{% set xs = [1] %}{{ xs.copy(1) }}", "no arguments"),
            ("{% set d = {} %}{{ d.get(1, 2, 3) }}", "at most 2"),
            ("{% set d = {} %}{{ d.items(1) }}", "no arguments"),
        ] {
            let plain = render(src).unwrap_err();
            let mutable = render(&format!("{PREAMBLE}{src}")).unwrap_err();
            assert!(plain.contains(needle), "{src}: {plain}");
            assert_eq!(plain, mutable, "{src}");
        }
    }

    #[test]
    fn tuple_unpacking_in_every_form() {
        both("{% set a, b = 1, 2 %}{{ a }}{{ b }}", "12");
        both("{% set a, b = (1, 2) %}{{ a }}{{ b }}", "12");
        both("{% set a, b = [1, 2] %}{{ a }}{{ b }}", "12");
        both(
            "{% set (a, b), c = (1, 2), 3 %}{{ a }}{{ b }}{{ c }}",
            "123",
        );
        both(
            "{% set a, (b, c) = 1, [2, 3] %}{{ a }}{{ b }}{{ c }}",
            "123",
        );
        both("{% set t = 1, %}{{ t | length }}{{ t[0] }}", "11");
        both("{% set t = 1, 2 %}{{ t | length }}{{ t[1] }}", "22");
        both(
            "{% for a, b in [(1, 2), (3, 4)] %}{{ a }}{{ b }}{% endfor %}",
            "1234",
        );
        both(
            "{% set ns = namespace(v=0) %}{% set ns.v = 1, 2 %}{{ ns.v | length }}",
            "2",
        );
        both(
            "{% set ns = namespace(v=0) %}{% set a, b = 1, 2 %}{% set ns.v = a + b %}{{ ns.v }}",
            "3",
        );
        both(
            "{% for a, b in [(1, 2)] %}{{ loop.index }}{{ a }}{{ b }}{% endfor %}",
            "112",
        );
        // Inside the other rewrites: Python's arithmetic, a stepped slice.
        both("{% set a, b = 7 // 2, 2 * 3 %}{{ a }}{{ b }}", "36");
        both(
            "{% set a, b = [1, 2][::-1], 3 %}{{ a | join }}{{ b }}",
            "213",
        );
        // The report: unpacking once the template has appended to a list.
        assert_eq!(
            render("{% set xs=[] %}{% do xs.append(1) %}{% set a, b = 1, 2 %}{{ a }}{{ b }}")
                .as_deref(),
            Ok("12")
        );
    }
}
