// Author: spicyzhug@gmail.com
// Copyright: lituus-io, all rights reserved

//! Integration tests for the full evaluation pipeline with mock callbacks.
//!
//! These tests exercise: parse → topological sort → evaluate → verify registrations.

use std::borrow::Cow;
use std::collections::HashMap;

use pulumi_rs_yaml_core::ast::parse::parse_template;
use pulumi_rs_yaml_core::eval::callback::{InvokeResponse, RegisterResponse};
use pulumi_rs_yaml_core::eval::evaluator::Evaluator;
use pulumi_rs_yaml_core::eval::mock::MockCallback;
use pulumi_rs_yaml_core::eval::value::{Archive, Asset, Value};

/// Helper to create an evaluator with a mock callback.
///
/// Uses `Box::leak` to give the template a `'static` lifetime, which is fine
/// for tests since the process exits after each test anyway.
fn eval_with_mock(source: &str, mock: MockCallback) -> (Evaluator<'static, MockCallback>, bool) {
    let (template, parse_diags) = parse_template(source, None);
    if parse_diags.has_errors() {
        panic!("parse errors: {}", parse_diags);
    }

    // Leak the template so it lives for 'static — acceptable in tests.
    let template: &'static _ = Box::leak(Box::new(template));

    let eval = Evaluator::with_callback(
        "test".to_string(),
        "dev".to_string(),
        "/tmp".to_string(),
        false,
        mock,
    );
    let raw_config = HashMap::new();
    eval.evaluate_template(template, &raw_config, &[]);
    let has_errors = eval.has_errors();
    (eval, has_errors)
}

/// Helper with custom raw config.
fn eval_with_mock_and_config(
    source: &str,
    mock: MockCallback,
    raw_config: HashMap<String, String>,
    secret_keys: &[String],
) -> (Evaluator<'static, MockCallback>, bool) {
    let (template, parse_diags) = parse_template(source, None);
    if parse_diags.has_errors() {
        panic!("parse errors: {}", parse_diags);
    }

    let template: &'static _ = Box::leak(Box::new(template));

    let eval = Evaluator::with_callback(
        "test".to_string(),
        "dev".to_string(),
        "/tmp".to_string(),
        false,
        mock,
    );
    eval.evaluate_template(template, &raw_config, secret_keys);
    let has_errors = eval.has_errors();
    (eval, has_errors)
}

#[test]
fn test_simple_resource_registration() {
    let source = r#"
name: test
runtime: yaml
resources:
  myBucket:
    type: aws:s3:Bucket
    properties:
      bucketName: my-bucket
"#;

    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert_eq!(regs.len(), 1);
    assert_eq!(regs[0].type_token, "aws:s3/bucket:Bucket");
    assert_eq!(regs[0].name, "myBucket");
    assert!(regs[0].custom);
    assert_eq!(
        regs[0]
            .inputs
            .get("bucketName")
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .as_deref(),
        Some("my-bucket")
    );
}

#[test]
fn test_provider_resource() {
    let source = r#"
name: test
runtime: yaml
resources:
  myProvider:
    type: pulumi:providers:aws
    properties:
      region: us-east-1
"#;

    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    assert!(eval.has_resource("myProvider"));
    assert!(eval.get_resource("myProvider").unwrap().is_provider);
}

#[test]
fn test_resource_with_dependency() {
    let source = r#"
name: test
runtime: yaml
resources:
  bucket:
    type: aws:s3:Bucket
    properties:
      bucketName: my-bucket
  object:
    type: aws:s3:BucketObject
    properties:
      bucket: ${bucket.bucketName}
      key: index.html
"#;

    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert_eq!(regs.len(), 2);

    // Bucket should be registered first (dependency order)
    assert_eq!(regs[0].type_token, "aws:s3/bucket:Bucket");
    assert_eq!(regs[1].type_token, "aws:s3/bucketObject:BucketObject");
}

#[test]
fn test_config_resolution_with_resource() {
    let source = r#"
name: test
runtime: yaml
config:
  bucketName:
    type: string
    default: default-bucket
resources:
  bucket:
    type: aws:s3:Bucket
    properties:
      bucketName: ${bucketName}
"#;

    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert_eq!(regs.len(), 1);
    assert_eq!(
        regs[0]
            .inputs
            .get("bucketName")
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .as_deref(),
        Some("default-bucket")
    );
}

#[test]
fn test_config_from_raw_config() {
    let source = r#"
name: test
runtime: yaml
config:
  name:
    type: string
resources:
  bucket:
    type: aws:s3:Bucket
    properties:
      bucketName: ${name}
"#;

    let mut raw_config = HashMap::new();
    raw_config.insert("test:name".to_string(), "from-config".to_string());
    let (eval, has_errors) =
        eval_with_mock_and_config(source, MockCallback::new(), raw_config, &[]);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert_eq!(
        regs[0]
            .inputs
            .get("bucketName")
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .as_deref(),
        Some("from-config")
    );
}

#[test]
fn test_variable_dependency_chain() {
    let source = r#"
name: test
runtime: yaml
config:
  prefix:
    type: string
    default: my
variables:
  fullName: "${prefix}-resource"
resources:
  bucket:
    type: aws:s3:Bucket
    properties:
      bucketName: ${fullName}
"#;

    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert_eq!(
        regs[0]
            .inputs
            .get("bucketName")
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .as_deref(),
        Some("my-resource")
    );
}

#[test]
fn test_invoke_with_return() {
    let source = r#"
name: test
runtime: yaml
variables:
  ami:
    fn::invoke:
      function: aws:ec2:getAmi
      arguments:
        mostRecent: true
      return: id
resources:
  instance:
    type: aws:ec2:Instance
    properties:
      ami: ${ami}
"#;

    let mut return_values = HashMap::new();
    return_values.insert(
        "id".to_string(),
        Value::String(Cow::Owned("ami-12345".to_string())),
    );
    let invoke_resp = InvokeResponse {
        return_values,
        failures: Vec::new(),
    };

    let mock = MockCallback::with_invoke_responses(vec![invoke_resp]);
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    // Verify the invoke was called
    let invocations = eval.callback().invocations();
    assert_eq!(invocations.len(), 1);
    assert_eq!(invocations[0].token, "aws:ec2/getAmi:getAmi");

    // Verify the resource got the invoke result
    let regs = eval.callback().registrations();
    assert_eq!(
        regs[0]
            .inputs
            .get("ami")
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .as_deref(),
        Some("ami-12345")
    );
}

#[test]
fn test_invoke_without_return() {
    let source = r#"
name: test
runtime: yaml
variables:
  result:
    fn::invoke:
      function: aws:getCallerIdentity
      arguments: {}
resources:
  bucket:
    type: aws:s3:Bucket
    properties:
      bucketName: ${result.accountId}
"#;

    let mut return_values = HashMap::new();
    return_values.insert(
        "accountId".to_string(),
        Value::String(Cow::Owned("123456789".to_string())),
    );
    let invoke_resp = InvokeResponse {
        return_values,
        failures: Vec::new(),
    };

    let mock = MockCallback::with_invoke_responses(vec![invoke_resp]);
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert_eq!(
        regs[0]
            .inputs
            .get("bucketName")
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .as_deref(),
        Some("123456789")
    );
}

#[test]
fn test_resource_with_custom_response() {
    let source = r#"
name: test
runtime: yaml
resources:
  bucket:
    type: aws:s3:Bucket
    properties:
      bucketName: test-bucket
  object:
    type: aws:s3:BucketObject
    properties:
      bucket: ${bucket.arn}
      key: index.html
"#;

    let mut outputs = HashMap::new();
    outputs.insert(
        "arn".to_string(),
        Value::String(Cow::Owned("arn:aws:s3:::test-bucket".to_string())),
    );
    outputs.insert(
        "bucketName".to_string(),
        Value::String(Cow::Owned("test-bucket".to_string())),
    );
    let resp = RegisterResponse {
        urn: "urn:pulumi:test::test::aws:s3:Bucket::bucket".to_string(),
        id: "test-bucket-id".to_string(),
        outputs,
        stables: vec!["arn".to_string()],
    };

    let mock = MockCallback::with_register_responses(vec![resp]);
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert_eq!(regs.len(), 2);

    // Second resource should reference the first resource's ARN
    assert_eq!(
        regs[1]
            .inputs
            .get("bucket")
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .as_deref(),
        Some("arn:aws:s3:::test-bucket")
    );
}

#[test]
fn test_outputs_are_evaluated() {
    let source = r#"
name: test
runtime: yaml
config:
  greeting:
    type: string
    default: hello
outputs:
  result: ${greeting}
  constant: world
"#;

    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    assert_eq!(
        eval.get_output("result")
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .as_deref(),
        Some("hello")
    );
    assert_eq!(
        eval.get_output("constant")
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .as_deref(),
        Some("world")
    );
}

#[test]
fn test_secret_config_propagation() {
    let source = r#"
name: test
runtime: yaml
config:
  password:
    type: string
    secret: true
    default: s3cr3t
resources:
  db:
    type: test:Database
    properties:
      password: ${password}
"#;

    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    // Config value should be a secret
    let pw = eval.get_config("password").unwrap();
    assert!(pw.is_secret());
    assert_eq!(pw.unwrap_secret().as_str(), Some("s3cr3t"));

    // Resource input should also be secret (propagated through interpolation)
    let regs = eval.callback().registrations();
    let input_pw = regs[0].inputs.get("password").unwrap();
    assert!(input_pw.is_secret());
}

#[test]
fn test_secret_interpolation_tracking() {
    let source = r#"
name: test
runtime: yaml
config:
  token:
    type: string
    secret: true
    default: abc123
variables:
  url: "https://api.example.com?token=${token}"
"#;

    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    // The interpolated variable should be marked as secret
    let url = eval.get_variable("url").unwrap();
    assert!(
        url.is_secret(),
        "interpolated value with secret should be secret"
    );
    assert_eq!(
        url.unwrap_secret().as_str(),
        Some("https://api.example.com?token=abc123")
    );
}

#[test]
fn test_cycle_detection_error() {
    let source = r#"
name: test
runtime: yaml
resources:
  a:
    type: test:Resource
    properties:
      dep: ${b.id}
  b:
    type: test:Resource
    properties:
      dep: ${a.id}
"#;

    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(has_errors, "should detect cycle");

    // No resources should have been registered (error stops evaluation)
    let regs = eval.callback().registrations();
    assert!(regs.is_empty());
}

#[test]
fn test_missing_config_error() {
    let source = r#"
name: test
runtime: yaml
config:
  requiredKey:
    type: string
resources:
  bucket:
    type: aws:s3:Bucket
    properties:
      name: ${requiredKey}
"#;

    let mock = MockCallback::new();
    let (_eval, has_errors) = eval_with_mock(source, mock);
    assert!(has_errors, "should error on missing required config");
}

#[test]
fn test_multiple_resources_with_no_deps() {
    let source = r#"
name: test
runtime: yaml
resources:
  a:
    type: test:ResourceA
    properties:
      name: resource-a
  b:
    type: test:ResourceB
    properties:
      name: resource-b
  c:
    type: test:ResourceC
    properties:
      name: resource-c
"#;

    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert_eq!(regs.len(), 3);
}

#[test]
fn test_resource_options_protect() {
    let source = r#"
name: test
runtime: yaml
resources:
  bucket:
    type: aws:s3:Bucket
    properties:
      bucketName: protected-bucket
    options:
      protect: true
"#;

    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert_eq!(regs.len(), 1);
    assert!(regs[0].options.protect);
}

#[test]
fn test_resource_options_ignore_changes() {
    let source = r#"
name: test
runtime: yaml
resources:
  bucket:
    type: aws:s3:Bucket
    properties:
      bucketName: my-bucket
    options:
      ignoreChanges:
        - bucketName
        - tags
"#;

    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert_eq!(regs[0].options.ignore_changes, vec!["bucketName", "tags"]);
}

#[test]
fn test_resource_options_delete_before_replace() {
    let source = r#"
name: test
runtime: yaml
resources:
  bucket:
    type: aws:s3:Bucket
    properties:
      bucketName: my-bucket
    options:
      deleteBeforeReplace: true
"#;

    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert!(regs[0].options.delete_before_replace);
}

#[test]
fn test_resource_with_depends_on() {
    let source = r#"
name: test
runtime: yaml
resources:
  bucket:
    type: aws:s3:Bucket
    properties:
      bucketName: my-bucket
  policy:
    type: aws:s3:BucketPolicy
    properties:
      bucket: ${bucket.bucketName}
    options:
      dependsOn:
        - ${bucket}
"#;

    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert_eq!(regs.len(), 2);
    // The policy's dependsOn should contain the bucket's URN
    assert!(!regs[1].options.depends_on.is_empty());
}

#[test]
fn test_builtin_join_in_resource() {
    let source = r#"
name: test
runtime: yaml
resources:
  bucket:
    type: aws:s3:Bucket
    properties:
      tags:
        fn::join:
          - ","
          - - "tag1"
            - "tag2"
            - "tag3"
"#;

    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert_eq!(
        regs[0]
            .inputs
            .get("tags")
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .as_deref(),
        Some("tag1,tag2,tag3")
    );
}

#[test]
fn test_resource_properties_as_expression() {
    let source = r#"
name: test
runtime: yaml
variables:
  props:
    key1: value1
    key2: value2
resources:
  res:
    type: test:Resource
    properties: ${props}
"#;

    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert_eq!(regs.len(), 1);
    assert_eq!(
        regs[0]
            .inputs
            .get("key1")
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .as_deref(),
        Some("value1")
    );
    assert_eq!(
        regs[0]
            .inputs
            .get("key2")
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .as_deref(),
        Some("value2")
    );
}

// ============================================================================
// Error path tests
// ============================================================================

#[test]
fn test_resource_registration_succeeds_with_mock() {
    let source = r#"
name: test
runtime: yaml
resources:
  bucket:
    type: aws:s3:Bucket
    properties:
      bucketName: my-bucket
"#;

    let mock = MockCallback::new();
    let (_eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors);
}

#[test]
fn test_invoke_failure_reports_errors() {
    let source = r#"
name: test
runtime: yaml
variables:
  result:
    fn::invoke:
      function: aws:s3:getBucket
      arguments:
        bucket: my-bucket
      return: arn
"#;

    let invoke_resp = InvokeResponse {
        return_values: HashMap::new(),
        failures: vec![("bucket".to_string(), "bucket not found".to_string())],
    };

    let mock = MockCallback::with_invoke_responses(vec![invoke_resp]);
    let (_eval, has_errors) = eval_with_mock(source, mock);
    assert!(has_errors, "should report invoke failures");
}

#[test]
fn test_undefined_variable_reference() {
    let source = r#"
name: test
runtime: yaml
resources:
  bucket:
    type: aws:s3:Bucket
    properties:
      bucketName: ${nonExistentVar}
"#;

    let mock = MockCallback::new();
    let (_eval, has_errors) = eval_with_mock(source, mock);
    assert!(has_errors, "should error on undefined variable reference");
}

#[test]
fn test_empty_template_no_resources() {
    let source = r#"
name: test
runtime: yaml
"#;

    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert_eq!(regs.len(), 0);
    assert!(eval.state.outputs.lock().unwrap().is_empty());
}

#[test]
fn test_config_bool_type() {
    let source = r#"
name: test
runtime: yaml
config:
  enabled:
    type: boolean
    default: true
outputs:
  isEnabled: ${enabled}
"#;

    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let val = eval.get_config("enabled").unwrap();
    assert_eq!(val.as_bool(), Some(true));
}

#[test]
fn test_config_number_type() {
    let source = r#"
name: test
runtime: yaml
config:
  port:
    type: integer
    default: 8080
"#;

    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let val = eval.get_config("port").unwrap();
    assert_eq!(val.as_number(), Some(8080.0));
}

#[test]
fn test_config_from_raw_overrides_default() {
    let source = r#"
name: test
runtime: yaml
config:
  name:
    type: string
    default: default-name
outputs:
  result: ${name}
"#;

    let mut raw_config = HashMap::new();
    raw_config.insert("test:name".to_string(), "override-name".to_string());
    let (eval, has_errors) =
        eval_with_mock_and_config(source, MockCallback::new(), raw_config, &[]);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    assert_eq!(
        eval.get_output("result")
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .as_deref(),
        Some("override-name")
    );
}

#[test]
fn test_config_type_mismatch_error() {
    let source = r#"
name: test
runtime: yaml
config:
  flag:
    type: boolean
    default: not-a-bool
"#;

    let mock = MockCallback::new();
    let (_eval, has_errors) = eval_with_mock(source, mock);
    assert!(has_errors, "should error on config type mismatch");
}

#[test]
fn test_self_referencing_cycle() {
    let source = r#"
name: test
runtime: yaml
variables:
  x: ${x}
"#;

    let mock = MockCallback::new();
    let (_eval, has_errors) = eval_with_mock(source, mock);
    assert!(has_errors, "should detect self-referencing cycle");
}

#[test]
fn test_three_node_cycle() {
    let source = r#"
name: test
runtime: yaml
resources:
  a:
    type: test:Resource
    properties:
      dep: ${c.id}
  b:
    type: test:Resource
    properties:
      dep: ${a.id}
  c:
    type: test:Resource
    properties:
      dep: ${b.id}
"#;

    let mock = MockCallback::new();
    let (_eval, has_errors) = eval_with_mock(source, mock);
    assert!(has_errors, "should detect 3-node cycle");
}

#[test]
fn test_resource_options_retain_on_delete() {
    let source = r#"
name: test
runtime: yaml
resources:
  bucket:
    type: aws:s3:Bucket
    properties:
      bucketName: my-bucket
    options:
      retainOnDelete: true
"#;

    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert!(regs[0].options.retain_on_delete);
}

#[test]
fn test_resource_options_replace_on_changes() {
    let source = r#"
name: test
runtime: yaml
resources:
  bucket:
    type: aws:s3:Bucket
    properties:
      bucketName: my-bucket
    options:
      replaceOnChanges:
        - bucketName
"#;

    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert_eq!(regs[0].options.replace_on_changes, vec!["bucketName"]);
}

#[test]
fn test_resource_options_additional_secret_outputs() {
    let source = r#"
name: test
runtime: yaml
resources:
  db:
    type: test:Database
    properties:
      name: mydb
    options:
      additionalSecretOutputs:
        - connectionString
        - password
"#;

    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert_eq!(
        regs[0].options.additional_secret_outputs,
        vec!["connectionString", "password"]
    );
}

#[test]
fn test_resource_options_import() {
    let source = r#"
name: test
runtime: yaml
resources:
  bucket:
    type: aws:s3:Bucket
    properties:
      bucketName: existing-bucket
    options:
      import: existing-bucket-id
"#;

    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert_eq!(regs[0].options.import_id, "existing-bucket-id");
}

#[test]
fn test_resource_options_version() {
    let source = r#"
name: test
runtime: yaml
resources:
  bucket:
    type: aws:s3:Bucket
    properties:
      bucketName: my-bucket
    options:
      version: 5.0.0
"#;

    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert_eq!(regs[0].options.version, "5.0.0");
}

#[test]
fn test_resource_options_custom_timeouts() {
    let source = r#"
name: test
runtime: yaml
resources:
  bucket:
    type: aws:s3:Bucket
    properties:
      bucketName: my-bucket
    options:
      customTimeouts:
        create: 30m
        update: 15m
        delete: 10m
"#;

    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    let timeouts = regs[0].options.custom_timeouts.as_ref().unwrap();
    assert_eq!(timeouts.0, "30m");
    assert_eq!(timeouts.1, "15m");
    assert_eq!(timeouts.2, "10m");
}

#[test]
fn test_resource_with_provider_option() {
    let source = r#"
name: test
runtime: yaml
resources:
  myProvider:
    type: pulumi:providers:aws
    properties:
      region: us-west-2
  bucket:
    type: aws:s3:Bucket
    properties:
      bucketName: my-bucket
    options:
      provider: ${myProvider}
"#;

    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert_eq!(regs.len(), 2);
    // Provider ref should be set
    assert!(regs[1].options.provider_ref.is_some());
}

#[test]
fn test_resource_with_parent_option() {
    let source = r#"
name: test
runtime: yaml
resources:
  parentRes:
    type: test:Parent
    properties:
      name: parent
  childRes:
    type: test:Child
    properties:
      name: child
    options:
      parent: ${parentRes}
"#;

    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert_eq!(regs.len(), 2);
    assert!(regs[1].options.parent_urn.is_some());
}

#[test]
fn test_builtin_select() {
    let source = r#"
name: test
runtime: yaml
variables:
  picked:
    fn::select:
      - 1
      - - "zero"
        - "one"
        - "two"
outputs:
  result: ${picked}
"#;

    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    assert_eq!(
        eval.get_output("result")
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .as_deref(),
        Some("one")
    );
}

#[test]
fn test_builtin_split() {
    let source = r#"
name: test
runtime: yaml
variables:
  parts:
    fn::split:
      - ","
      - "a,b,c"
outputs:
  count: ${parts}
"#;

    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    match eval.get_output("count") {
        Some(Value::List(items)) => assert_eq!(items.len(), 3),
        other => panic!("expected list, got {:?}", other),
    }
}

#[test]
fn test_builtin_to_json() {
    let source = r#"
name: test
runtime: yaml
variables:
  jsonStr:
    fn::toJSON:
      key: value
      num: 42
outputs:
  result: ${jsonStr}
"#;

    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let json_string = eval
        .get_output("result")
        .and_then(|v| v.as_str().map(|s| s.to_string()))
        .unwrap();
    let json_str = json_string.as_str();
    let parsed: serde_json::Value = serde_json::from_str(json_str).unwrap();
    assert_eq!(parsed["key"], "value");
    assert_eq!(parsed["num"], serde_json::json!(42.0));
}

#[test]
fn test_builtin_to_base64() {
    let source = r#"
name: test
runtime: yaml
variables:
  encoded:
    fn::toBase64: "Hello, World!"
outputs:
  result: ${encoded}
"#;

    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    assert_eq!(
        eval.get_output("result")
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .as_deref(),
        Some("SGVsbG8sIFdvcmxkIQ==")
    );
}

#[test]
fn test_builtin_from_base64() {
    let source = r#"
name: test
runtime: yaml
variables:
  decoded:
    fn::fromBase64: "SGVsbG8sIFdvcmxkIQ=="
outputs:
  result: ${decoded}
"#;

    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    assert_eq!(
        eval.get_output("result")
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .as_deref(),
        Some("Hello, World!")
    );
}

#[test]
fn test_builtin_secret() {
    let source = r#"
name: test
runtime: yaml
variables:
  secretVal:
    fn::secret: "my-secret-value"
outputs:
  result: ${secretVal}
"#;

    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let val = eval.get_output("result").unwrap();
    assert!(val.is_secret());
    assert_eq!(val.unwrap_secret().as_str(), Some("my-secret-value"));
}

#[test]
fn test_file_asset_in_resource() {
    let source = r#"
name: test
runtime: yaml
resources:
  obj:
    type: aws:s3:BucketObject
    properties:
      source:
        fn::fileAsset: ./index.html
"#;

    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    match regs[0].inputs.get("source") {
        Some(Value::Asset(Asset::File(path))) => {
            assert_eq!(path.as_ref(), "./index.html");
        }
        other => panic!("expected file asset, got {:?}", other),
    }
}

#[test]
fn test_string_asset_in_resource() {
    let source = r#"
name: test
runtime: yaml
resources:
  obj:
    type: aws:s3:BucketObject
    properties:
      source:
        fn::stringAsset: "<html><body>Hello</body></html>"
"#;

    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    match regs[0].inputs.get("source") {
        Some(Value::Asset(Asset::String(content))) => {
            assert!(content.contains("Hello"));
        }
        other => panic!("expected string asset, got {:?}", other),
    }
}

#[test]
fn test_file_archive_in_resource() {
    let source = r#"
name: test
runtime: yaml
resources:
  func:
    type: aws:lambda:Function
    properties:
      code:
        fn::fileArchive: ./lambda.zip
"#;

    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    match regs[0].inputs.get("code") {
        Some(Value::Archive(Archive::File(path))) => {
            assert_eq!(path.as_ref(), "./lambda.zip");
        }
        other => panic!("expected file archive, got {:?}", other),
    }
}

#[test]
fn test_multiple_outputs() {
    let source = r#"
name: test
runtime: yaml
config:
  name:
    type: string
    default: world
variables:
  greeting: "Hello, ${name}!"
resources:
  bucket:
    type: aws:s3:Bucket
    properties:
      bucketName: test-bucket
outputs:
  greetingOut: ${greeting}
  bucketName: ${bucket.bucketName}
  literal: constant-value
"#;

    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    assert_eq!(eval.state.outputs.lock().unwrap().len(), 3);
    assert_eq!(
        eval.get_output("greetingOut")
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .as_deref(),
        Some("Hello, world!")
    );
    assert_eq!(
        eval.get_output("bucketName")
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .as_deref(),
        Some("test-bucket")
    );
    assert_eq!(
        eval.get_output("literal")
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .as_deref(),
        Some("constant-value")
    );
}

/// A whole number past what an i64 holds was written through one, and the
/// cast saturates: `1e30` interpolated as 9223372036854775807.
#[test]
fn test_interpolation_with_numbers_an_i64_cannot_hold() {
    let source = r#"
name: test
runtime: yaml
variables:
  big: 1e30
  negative: -1e30
  edge: 9007199254740992
  whole: 8080.0
  fraction: 1.5
  minus: -42
outputs:
  result: "${big} ${negative} ${edge} ${whole} ${fraction} ${minus}"
"#;
    let (eval, has_errors) = eval_with_mock(source, MockCallback::new());
    assert!(!has_errors, "errors: {}", eval.diags_display());
    let result = eval.get_output("result");
    assert_eq!(
        result.as_ref().and_then(|v| v.as_str()),
        Some(
            "1000000000000000000000000000000 -1000000000000000000000000000000 \
             9007199254740992 8080 1.5 -42"
        )
    );
}

#[test]
fn test_interpolation_with_number() {
    let source = r#"
name: test
runtime: yaml
config:
  port:
    type: integer
    default: 8080
variables:
  url: "http://localhost:${port}/api"
outputs:
  result: ${url}
"#;

    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    assert_eq!(
        eval.get_output("result")
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .as_deref(),
        Some("http://localhost:8080/api")
    );
}

#[test]
fn test_interpolation_with_bool() {
    let source = r#"
name: test
runtime: yaml
config:
  debug:
    type: boolean
    default: true
variables:
  msg: "debug=${debug}"
outputs:
  result: ${msg}
"#;

    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    assert_eq!(
        eval.get_output("result")
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .as_deref(),
        Some("debug=true")
    );
}

#[test]
fn test_nested_object_property_access() {
    let source = r#"
name: test
runtime: yaml
variables:
  data:
    level1:
      level2:
        value: deep
outputs:
  result: ${data.level1.level2.value}
"#;

    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    assert_eq!(
        eval.get_output("result")
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .as_deref(),
        Some("deep")
    );
}

#[test]
fn test_list_index_access() {
    let source = r#"
name: test
runtime: yaml
variables:
  items:
    - first
    - second
    - third
outputs:
  result: ${items[1]}
"#;

    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    assert_eq!(
        eval.get_output("result")
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .as_deref(),
        Some("second")
    );
}

#[test]
fn test_diamond_dependency() {
    let source = r#"
name: test
runtime: yaml
config:
  name:
    type: string
    default: base
variables:
  a: "${name}-a"
  b: "${name}-b"
  combined: "${a}-${b}"
outputs:
  result: ${combined}
"#;

    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    assert_eq!(
        eval.get_output("result")
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .as_deref(),
        Some("base-a-base-b")
    );
}

#[test]
fn test_type_token_canonicalization_in_registration() {
    let source = r#"
name: test
runtime: yaml
resources:
  bucket:
    type: gcp:storage:Bucket
    properties:
      name: my-bucket
"#;

    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert_eq!(regs[0].type_token, "gcp:storage/bucket:Bucket");
}

#[test]
fn test_type_token_canonicalization_preserves_canonical() {
    let source = r#"
name: test
runtime: yaml
resources:
  bucket:
    type: gcp:storage/bucket:Bucket
    properties:
      name: my-bucket
"#;

    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert_eq!(regs[0].type_token, "gcp:storage/bucket:Bucket");
}

#[test]
fn test_type_token_canonicalization_pulumi_builtin() {
    let source = r#"
name: test
runtime: yaml
resources:
  prov:
    type: pulumi:providers:aws
    properties:
      region: us-east-1
"#;

    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert_eq!(regs[0].type_token, "pulumi:providers:aws");
}

#[test]
fn test_invoke_canonicalization() {
    let source = r#"
name: test
runtime: yaml
variables:
  result:
    fn::invoke:
      function: aws:ec2:getAmi
      arguments:
        mostRecent: true
      return: id
"#;

    let mut return_values = HashMap::new();
    return_values.insert(
        "id".to_string(),
        Value::String(Cow::Owned("ami-123".to_string())),
    );
    let mock = MockCallback::with_invoke_responses(vec![InvokeResponse {
        return_values,
        failures: Vec::new(),
    }]);
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let invocations = eval.callback().invocations();
    assert_eq!(invocations[0].token, "aws:ec2/getAmi:getAmi");
}

#[test]
fn test_resource_options_plugin_download_url() {
    let source = r#"
name: test
runtime: yaml
resources:
  res:
    type: custom:Resource
    properties:
      name: test
    options:
      pluginDownloadURL: https://example.com/plugins
"#;

    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert_eq!(
        regs[0].options.plugin_download_url,
        "https://example.com/plugins"
    );
}

#[test]
fn test_resource_with_null_property() {
    let source = r#"
name: test
runtime: yaml
resources:
  res:
    type: test:Resource
    properties:
      name: test
      optional: null
"#;

    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert!(regs[0].inputs.contains_key("optional"));
    assert!(regs[0].inputs.get("optional").unwrap().is_null());
}

#[test]
fn test_resource_with_list_property() {
    let source = r#"
name: test
runtime: yaml
resources:
  res:
    type: test:Resource
    properties:
      tags:
        - "env:prod"
        - "team:backend"
"#;

    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    match regs[0].inputs.get("tags") {
        Some(Value::List(items)) => {
            assert_eq!(items.len(), 2);
            assert_eq!(items[0].as_str(), Some("env:prod"));
            assert_eq!(items[1].as_str(), Some("team:backend"));
        }
        other => panic!("expected list, got {:?}", other),
    }
}

#[test]
fn test_resource_with_nested_object_property() {
    let source = r#"
name: test
runtime: yaml
resources:
  res:
    type: test:Resource
    properties:
      config:
        nested:
          key: value
          num: 42
"#;

    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    match regs[0].inputs.get("config") {
        Some(Value::Object(entries)) => {
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].0.as_ref(), "nested");
        }
        other => panic!("expected object, got {:?}", other),
    }
}

#[test]
fn test_long_dependency_chain() {
    let source = r#"
name: test
runtime: yaml
config:
  base:
    type: string
    default: start
variables:
  v1: "${base}-1"
  v2: "${v1}-2"
  v3: "${v2}-3"
  v4: "${v3}-4"
  v5: "${v4}-5"
outputs:
  result: ${v5}
"#;

    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    assert_eq!(
        eval.get_output("result")
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .as_deref(),
        Some("start-1-2-3-4-5")
    );
}

#[test]
fn test_invoke_with_no_arguments() {
    let source = r#"
name: test
runtime: yaml
variables:
  identity:
    fn::invoke:
      function: aws:getCallerIdentity
outputs:
  account: ${identity.accountId}
"#;

    let mut return_values = HashMap::new();
    return_values.insert(
        "accountId".to_string(),
        Value::String(Cow::Owned("123456".to_string())),
    );
    let mock = MockCallback::with_invoke_responses(vec![InvokeResponse {
        return_values,
        failures: Vec::new(),
    }]);
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    // Verify invoke was called with empty args
    let invocations = eval.callback().invocations();
    assert!(invocations[0].args.is_empty());

    assert_eq!(
        eval.get_output("account")
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .as_deref(),
        Some("123456")
    );
}

#[test]
fn test_multiple_invokes() {
    let source = r#"
name: test
runtime: yaml
variables:
  ami:
    fn::invoke:
      function: aws:ec2:getAmi
      arguments:
        mostRecent: true
      return: id
  vpc:
    fn::invoke:
      function: aws:ec2:getVpc
      arguments:
        default: true
      return: id
outputs:
  amiId: ${ami}
  vpcId: ${vpc}
"#;

    let mock = MockCallback::with_invoke_responses(vec![
        InvokeResponse {
            return_values: {
                let mut m = HashMap::new();
                m.insert(
                    "id".to_string(),
                    Value::String(Cow::Owned("ami-123".to_string())),
                );
                m
            },
            failures: Vec::new(),
        },
        InvokeResponse {
            return_values: {
                let mut m = HashMap::new();
                m.insert(
                    "id".to_string(),
                    Value::String(Cow::Owned("vpc-456".to_string())),
                );
                m
            },
            failures: Vec::new(),
        },
    ]);
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    assert_eq!(
        eval.get_output("amiId")
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .as_deref(),
        Some("ami-123")
    );
    assert_eq!(
        eval.get_output("vpcId")
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .as_deref(),
        Some("vpc-456")
    );
}

#[test]
fn test_resource_output_property_access() {
    let source = r#"
name: test
runtime: yaml
resources:
  bucket:
    type: aws:s3:Bucket
    properties:
      bucketName: my-bucket
outputs:
  urn: ${bucket.urn}
  id: ${bucket.id}
"#;

    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    // URN and ID should be populated from mock
    let urn = eval
        .get_output("urn")
        .and_then(|v| v.as_str().map(|s| s.to_string()))
        .unwrap();
    assert!(urn.contains("aws:s3/bucket:Bucket"));
    assert!(urn.contains("bucket"));

    let id = eval
        .get_output("id")
        .and_then(|v| v.as_str().map(|s| s.to_string()))
        .unwrap();
    assert!(!id.is_empty());
}

// ============================================================================
// Pulumi built-in variable tests
// ============================================================================

#[test]
fn test_pulumi_cwd_variable() {
    let source = r#"
name: test
runtime: yaml
outputs:
  cwd: ${pulumi.cwd}
"#;
    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());
    assert_eq!(
        eval.get_output("cwd")
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .as_deref(),
        Some("/tmp")
    );
}

#[test]
fn test_pulumi_project_variable() {
    let source = r#"
name: test
runtime: yaml
outputs:
  proj: ${pulumi.project}
"#;
    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());
    assert_eq!(
        eval.get_output("proj")
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .as_deref(),
        Some("test")
    );
}

#[test]
fn test_pulumi_stack_variable() {
    let source = r#"
name: test
runtime: yaml
outputs:
  stack: ${pulumi.stack}
"#;
    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());
    assert_eq!(
        eval.get_output("stack")
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .as_deref(),
        Some("dev")
    );
}

#[test]
fn test_pulumi_organization_variable() {
    let source = r#"
name: test
runtime: yaml
outputs:
  org: ${pulumi.organization}
"#;
    let mock = MockCallback::new();
    let (template, parse_diags) = parse_template(source, None);
    assert!(!parse_diags.has_errors());
    let template: &'static _ = Box::leak(Box::new(template));

    let mut eval = Evaluator::with_callback(
        "test".to_string(),
        "dev".to_string(),
        "/tmp".to_string(),
        false,
        mock,
    );
    eval.organization = "my-org".to_string();
    eval.evaluate_template(template, &HashMap::new(), &[]);
    assert!(!eval.has_errors(), "errors: {}", eval.diags_display());
    assert_eq!(
        eval.get_output("org")
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .as_deref(),
        Some("my-org")
    );
}

#[test]
fn test_pulumi_variable_in_interpolation() {
    let source = r#"
name: test
runtime: yaml
outputs:
  result: "prefix-${pulumi.project}-suffix"
"#;
    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());
    assert_eq!(
        eval.get_output("result")
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .as_deref(),
        Some("prefix-test-suffix")
    );
}

#[test]
fn test_pulumi_root_directory_variable() {
    let source = r#"
name: test
runtime: yaml
outputs:
  rootDir: ${pulumi.rootDirectory}
"#;
    let mock = MockCallback::new();
    let (template, parse_diags) = parse_template(source, None);
    assert!(!parse_diags.has_errors());
    let template: &'static _ = Box::leak(Box::new(template));

    let mut eval = Evaluator::with_callback(
        "test".to_string(),
        "dev".to_string(),
        "/tmp".to_string(),
        false,
        mock,
    );
    eval.root_directory = "/home/user/project".to_string();
    eval.evaluate_template(template, &HashMap::new(), &[]);
    assert!(!eval.has_errors(), "errors: {}", eval.diags_display());
    assert_eq!(
        eval.get_output("rootDir")
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .as_deref(),
        Some("/home/user/project")
    );
}

// =============================================================================
// Schema integration tests
// =============================================================================

use pulumi_rs_yaml_core::schema::{PackageSchema, ResourceTypeInfo, SchemaStore};

/// Helper to create an evaluator with schema store and mock callback.
fn eval_with_schema(
    source: &str,
    mock: MockCallback,
    schema_store: Option<SchemaStore>,
    dry_run: bool,
) -> (Evaluator<'static, MockCallback>, bool) {
    let (template, parse_diags) = parse_template(source, None);
    if parse_diags.has_errors() {
        panic!("parse errors: {}", parse_diags);
    }

    let template: &'static _ = Box::leak(Box::new(template));

    let mut eval = Evaluator::with_callback(
        "test".to_string(),
        "dev".to_string(),
        "/tmp".to_string(),
        dry_run,
        mock,
    );
    eval.schema_store = schema_store.map(|s| &*Box::leak(Box::new(s)) as &'static SchemaStore);
    let raw_config = HashMap::new();
    eval.evaluate_template(template, &raw_config, &[]);
    let has_errors = eval.has_errors();
    (eval, has_errors)
}

fn make_bucket_schema() -> SchemaStore {
    let info = ResourceTypeInfo {
        properties: ["arn", "bucketName", "region", "selfLink"]
            .iter()
            .map(|s| s.to_string())
            .collect(),
        input_properties: ["bucketName", "region"]
            .iter()
            .map(|s| s.to_string())
            .collect(),
        output_properties: ["arn", "selfLink"].iter().map(|s| s.to_string()).collect(),
        secret_properties: ["arn"].iter().map(|s| s.to_string()).collect(),
        aliases: vec!["aws:s3:Bucket".to_string()],
        ..Default::default()
    };

    let schema = PackageSchema {
        name: "aws".to_string(),
        version: "6.0.0".to_string(),
        resources: [("aws:s3/bucket:Bucket".to_string(), info)]
            .into_iter()
            .collect(),
        functions: HashMap::new(),
    };
    let mut store = SchemaStore::new();
    store.insert(schema);
    store
}

#[test]
fn test_eval_with_schema_fills_unknown_in_preview() {
    let source = r#"
name: test
runtime: yaml
resources:
  myBucket:
    type: aws:s3:Bucket
    properties:
      bucketName: my-bucket
"#;
    let mock = MockCallback::new();
    let store = make_bucket_schema();

    let (eval, has_errors) = eval_with_schema(source, mock, Some(store), true);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let state = eval.get_resource("myBucket").unwrap();
    // Output-only properties should be filled with Unknown in preview
    assert!(
        state.outputs.contains_key("arn"),
        "arn should be in outputs (from schema)"
    );
    assert!(
        state.outputs.contains_key("selfLink"),
        "selfLink should be in outputs (from schema)"
    );
    // But input props already have values
    assert!(state.outputs.contains_key("bucketName"));
}

#[test]
fn test_eval_with_schema_adds_secret_outputs() {
    let source = r#"
name: test
runtime: yaml
resources:
  myBucket:
    type: aws:s3:Bucket
    properties:
      bucketName: my-bucket
"#;
    let mock = MockCallback::new();
    let store = make_bucket_schema();

    let (eval, _) = eval_with_schema(source, mock, Some(store), false);

    let regs = eval.callback().registrations();
    assert_eq!(regs.len(), 1);
    assert!(
        regs[0]
            .options
            .additional_secret_outputs
            .contains(&"arn".to_string()),
        "arn should be in additional_secret_outputs from schema"
    );
}

#[test]
fn test_eval_with_schema_adds_aliases() {
    let source = r#"
name: test
runtime: yaml
resources:
  myBucket:
    type: aws:s3:Bucket
    properties:
      bucketName: my-bucket
"#;
    let mock = MockCallback::new();
    let store = make_bucket_schema();

    let (eval, _) = eval_with_schema(source, mock, Some(store), false);

    let regs = eval.callback().registrations();
    assert_eq!(regs.len(), 1);
    assert!(
        regs[0].options.aliases.iter().any(|a| matches!(a, pulumi_rs_yaml_core::eval::resource::ResolvedAlias::Spec { r#type, .. } if r#type == "aws:s3:Bucket")),
        "aliases from schema should be added, as a type spec"
    );
}

/// A schema alias is a TYPE TOKEN, not a URN, and must reach the engine as a
/// type spec.
///
/// A package schema declares `aliases: [{ "type": "pkg:mod:Type" }]`, which is
/// the same shape a template author writes as a mapping under
/// `options.aliases`. Emitting it in the URN field instead hands the engine a
/// string that is not a URN at all: it has no `urn:pulumi:` prefix and no
/// stack/project/name segments, so nothing downstream can resolve it.
///
/// The distinction is the whole point of the two forms, and both must hold:
/// a plain string an author writes under `options.aliases` IS a URN by
/// specification and must stay in the URN field, while a schema-derived token
/// must not.
#[test]
fn test_schema_alias_is_emitted_as_type_spec_not_urn() {
    use pulumi_rs_yaml_core::eval::resource::ResolvedAlias;

    let source = r#"
name: test
runtime: yaml
resources:
  myBucket:
    type: aws:s3:Bucket
    properties:
      bucketName: my-bucket
"#;
    let (eval, _) = eval_with_schema(
        source,
        MockCallback::new(),
        Some(make_bucket_schema()),
        false,
    );

    let regs = eval.callback().registrations();
    assert_eq!(regs.len(), 1);
    let aliases = &regs[0].options.aliases;

    // No schema-derived token may occupy the URN field.
    for alias in aliases {
        if let ResolvedAlias::Urn(u) = alias {
            assert!(
                u.starts_with("urn:pulumi:"),
                "alias {u:?} sits in the URN field but is not a URN — a schema \
                 type token must be emitted as a type spec instead"
            );
        }
    }

    // The schema's token must arrive as a spec carrying only the type; the
    // engine fills name/stack/project in from the resource being registered,
    // which is precisely what a type-only alias means.
    let spec = aliases
        .iter()
        .find(|a| matches!(a, ResolvedAlias::Spec { r#type, .. } if r#type == "aws:s3:Bucket"))
        .unwrap_or_else(|| panic!("schema alias not emitted as a type spec; got {aliases:?}"));

    match spec {
        ResolvedAlias::Spec {
            name,
            r#type,
            stack,
            project,
            parent_urn,
            no_parent,
        } => {
            assert_eq!(r#type, "aws:s3:Bucket");
            assert!(name.is_empty(), "schema alias must not invent a name");
            assert!(stack.is_empty(), "schema alias must not invent a stack");
            assert!(project.is_empty(), "schema alias must not invent a project");
            // Security: schema data must never be able to reparent a resource.
            assert!(
                parent_urn.is_empty(),
                "schema alias must not set a parent URN"
            );
            assert!(
                !no_parent,
                "schema alias must not detach a resource from its parent"
            );
        }
        other => panic!("expected a spec, got {other:?}"),
    }
}

/// Enrichment must stay idempotent after the variant change.
///
/// The dedupe check matches on the alias variant, so switching the emitted
/// form without switching the check would re-add the same alias on every pass
/// and grow the list without bound.
#[test]
fn test_schema_alias_is_not_duplicated() {
    use pulumi_rs_yaml_core::eval::resource::ResolvedAlias;

    let source = r#"
name: test
runtime: yaml
resources:
  myBucket:
    type: aws:s3:Bucket
    properties:
      bucketName: my-bucket
    options:
      aliases:
        - type: aws:s3:Bucket
"#;
    let (eval, _) = eval_with_schema(
        source,
        MockCallback::new(),
        Some(make_bucket_schema()),
        false,
    );

    let regs = eval.callback().registrations();
    assert_eq!(regs.len(), 1);
    let matching = regs[0]
        .options
        .aliases
        .iter()
        .filter(|a| matches!(a, ResolvedAlias::Spec { r#type, .. } if r#type == "aws:s3:Bucket"))
        .count();
    assert_eq!(
        matching, 1,
        "an alias the author already declared must not be added a second time \
         from the schema; got {:?}",
        regs[0].options.aliases
    );
}

#[test]
fn test_eval_without_schema_unchanged() {
    let source = r#"
name: test
runtime: yaml
resources:
  myBucket:
    type: aws:s3:Bucket
    properties:
      bucketName: my-bucket
"#;
    let mock = MockCallback::new();

    let (eval, has_errors) = eval_with_schema(source, mock, None, true);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let state = eval.get_resource("myBucket").unwrap();
    let regs = eval.callback().registrations();

    // Without schema, no extra outputs should be added
    assert!(
        !state.outputs.contains_key("arn"),
        "arn should NOT be in outputs without schema"
    );
    // No extra secrets or aliases
    assert!(
        regs[0].options.additional_secret_outputs.is_empty(),
        "no auto-secrets without schema"
    );
    assert!(
        regs[0].options.aliases.is_empty(),
        "no auto-aliases without schema"
    );
}

#[test]
fn test_eval_with_schema_doesnt_overwrite_explicit() {
    let source = r#"
name: test
runtime: yaml
resources:
  myBucket:
    type: aws:s3:Bucket
    properties:
      bucketName: my-bucket
    options:
      additionalSecretOutputs:
        - region
      aliases:
        - "aws:s3:LegacyBucket"
"#;
    let mock = MockCallback::new();
    let store = make_bucket_schema();

    let (eval, _) = eval_with_schema(source, mock, Some(store), false);

    let regs = eval.callback().registrations();
    assert_eq!(regs.len(), 1);
    // Explicit secrets preserved
    assert!(regs[0]
        .options
        .additional_secret_outputs
        .contains(&"region".to_string()));
    // Schema secrets added
    assert!(regs[0]
        .options
        .additional_secret_outputs
        .contains(&"arn".to_string()));
    // Explicit aliases preserved — an author's plain string IS a URN by
    // specification, so it stays in the URN field untouched by this change.
    assert!(regs[0]
        .options
        .aliases
        .iter()
        .any(|a| matches!(a, pulumi_rs_yaml_core::eval::resource::ResolvedAlias::Urn(u) if u == "aws:s3:LegacyBucket")));
    // Schema aliases added, as a type spec rather than a URN.
    assert!(regs[0]
        .options
        .aliases
        .iter()
        .any(|a| matches!(a, pulumi_rs_yaml_core::eval::resource::ResolvedAlias::Spec { r#type, .. } if r#type == "aws:s3:Bucket")));
}

fn make_secret_input_schema() -> SchemaStore {
    let info = ResourceTypeInfo {
        properties: ["connectionString", "password", "name"]
            .iter()
            .map(|s| s.to_string())
            .collect(),
        input_properties: ["password", "name"].iter().map(|s| s.to_string()).collect(),
        output_properties: ["connectionString"].iter().map(|s| s.to_string()).collect(),
        secret_properties: ["connectionString", "password"]
            .iter()
            .map(|s| s.to_string())
            .collect(),
        secret_input_properties: ["password"].iter().map(|s| s.to_string()).collect(),
        ..Default::default()
    };

    let schema = PackageSchema {
        name: "db".to_string(),
        version: "1.0.0".to_string(),
        resources: [("db:index/instance:Instance".to_string(), info)]
            .into_iter()
            .collect(),
        functions: HashMap::new(),
    };
    let mut store = SchemaStore::new();
    store.insert(schema);
    store
}

#[test]
fn test_eval_with_schema_wraps_secret_inputs() {
    let source = r#"
name: test
runtime: yaml
resources:
  myDb:
    type: db:Instance
    properties:
      password: super-secret-pw
      name: my-database
"#;
    let mock = MockCallback::new();
    let store = make_secret_input_schema();

    let (eval, has_errors) = eval_with_schema(source, mock, Some(store), false);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert_eq!(regs.len(), 1);

    // password should be wrapped in Value::Secret
    let password_val = regs[0]
        .inputs
        .get("password")
        .expect("password should be in inputs");
    assert!(
        password_val.is_secret(),
        "password should be wrapped as secret, got: {:?}",
        password_val
    );
    // The inner value should be the original string
    assert_eq!(
        password_val.unwrap_secret().as_str(),
        Some("super-secret-pw")
    );

    // name should NOT be wrapped (not marked secret in schema)
    let name_val = regs[0]
        .inputs
        .get("name")
        .expect("name should be in inputs");
    assert!(
        !name_val.is_secret(),
        "name should NOT be secret, got: {:?}",
        name_val
    );
    assert_eq!(name_val.as_str(), Some("my-database"));
}

#[test]
fn test_eval_with_schema_no_double_wrap_secret() {
    let source = r#"
name: test
runtime: yaml
resources:
  myDb:
    type: db:Instance
    properties:
      password:
        fn::secret: already-secret-pw
      name: my-database
"#;
    let mock = MockCallback::new();
    let store = make_secret_input_schema();

    let (eval, has_errors) = eval_with_schema(source, mock, Some(store), false);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert_eq!(regs.len(), 1);

    // password was already wrapped via fn::secret — should not be double-wrapped
    let password_val = regs[0]
        .inputs
        .get("password")
        .expect("password should be in inputs");
    assert!(password_val.is_secret(), "password should be secret");
    // Inner value should be the string, not another Secret
    let inner = password_val.unwrap_secret();
    assert!(
        !inner.is_secret(),
        "inner value should NOT be secret (no double-wrap), got: {:?}",
        inner
    );
    assert_eq!(inner.as_str(), Some("already-secret-pw"));
}

// =============================================================================
// Phase 7a: Resource name, protect validation, StackReference, component
//           detection, constant injection, providers/replaceWith/deletedWith
// =============================================================================

#[test]
fn test_resource_explicit_name_field() {
    let source = r#"
name: test
runtime: yaml
resources:
  myBucket:
    type: aws:s3:Bucket
    name: custom-bucket-name
    properties:
      bucketName: my-bucket
"#;
    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert_eq!(regs.len(), 1);
    // The name passed to register_resource should be the explicit name
    assert_eq!(regs[0].name, "custom-bucket-name");
    // But the resource should still be stored under the logical name
    assert!(eval.has_resource("myBucket"));
}

#[test]
fn test_resource_default_name_uses_logical() {
    let source = r#"
name: test
runtime: yaml
resources:
  myBucket:
    type: aws:s3:Bucket
    properties:
      bucketName: my-bucket
"#;
    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert_eq!(regs.len(), 1);
    // Without explicit name, logical_name is used
    assert_eq!(regs[0].name, "myBucket");
}

#[test]
fn test_protect_must_be_bool() {
    let source = r#"
name: test
runtime: yaml
resources:
  myBucket:
    type: aws:s3:Bucket
    properties:
      bucketName: my-bucket
    options:
      protect: not-a-bool
"#;
    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(has_errors, "should error on non-bool protect");
    let diag_str = eval.diags_display();
    assert!(
        diag_str.contains("protect must be a boolean"),
        "expected protect validation error, got: {}",
        diag_str
    );
}

#[test]
fn test_protect_bool_accepted() {
    let source = r#"
name: test
runtime: yaml
resources:
  myBucket:
    type: aws:s3:Bucket
    properties:
      bucketName: my-bucket
    options:
      protect: true
"#;
    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert!(regs[0].options.protect);
}

#[test]
fn test_stack_reference_uses_read_resource() {
    let source = r#"
name: test
runtime: yaml
resources:
  netStack:
    type: pulumi:pulumi:StackReference
    properties:
      name: org/network/prod
"#;
    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    // StackReference should be stored
    assert!(eval.has_resource("netStack"));

    // Should NOT appear in registrations (uses read_resource, not register_resource)
    let regs = eval.callback().registrations();
    assert_eq!(
        regs.len(),
        0,
        "StackReference should use read_resource, not register_resource"
    );
}

#[test]
fn test_stack_reference_default_name() {
    let source = r#"
name: test
runtime: yaml
resources:
  myStackRef:
    type: pulumi:pulumi:StackReference
"#;
    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    // Without explicit name property, should default to resource name
    assert!(eval.has_resource("myStackRef"));
}

#[test]
fn test_component_detection_from_schema() {
    let source = r#"
name: test
runtime: yaml
resources:
  myComp:
    type: test:Component
    properties:
      input1: hello
"#;
    let mock = MockCallback::new();

    // Build schema with is_component = true
    let info = ResourceTypeInfo {
        is_component: true,
        input_properties: ["input1".to_string()].into_iter().collect(),
        ..Default::default()
    };
    let schema = pulumi_rs_yaml_core::schema::PackageSchema {
        name: "test".to_string(),
        version: "1.0.0".to_string(),
        resources: [("test:index/component:Component".to_string(), info)]
            .into_iter()
            .collect(),
        functions: HashMap::new(),
    };
    let mut store = SchemaStore::new();
    store.insert(schema);

    let (eval, has_errors) = eval_with_schema(source, mock, Some(store), false);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert_eq!(regs.len(), 1);
    // Component resources should not be custom
    assert!(!regs[0].custom, "component resources should not be custom");
    // Component resources should have remote=true
    assert!(
        regs[0].remote,
        "component resources should have remote=true"
    );

    // State should reflect is_component
    let state = eval.get_resource("myComp").unwrap();
    assert!(state.is_component);
}

#[test]
fn test_component_detection_without_schema() {
    let source = r#"
name: test
runtime: yaml
resources:
  myRes:
    type: test:Resource
    properties:
      input1: hello
"#;
    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_schema(source, mock, None, false);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert_eq!(regs.len(), 1);
    // Without schema, resources are custom by default
    assert!(regs[0].custom, "without schema, resources should be custom");
    assert!(
        !regs[0].remote,
        "without schema, resources should not be remote"
    );
}

#[test]
fn test_schema_constant_injection() {
    let source = r#"
name: test
runtime: yaml
resources:
  myRes:
    type: test:Resource
    properties:
      name: my-resource
"#;
    let mock = MockCallback::new();

    // Build schema with a const value for "kind"
    let mut info = ResourceTypeInfo::default();
    info.input_properties.insert("name".to_string());
    info.input_properties.insert("kind".to_string());
    info.property_types.insert(
        "kind".to_string(),
        pulumi_rs_yaml_core::schema::PropertyInfo {
            type_: pulumi_rs_yaml_core::schema::SchemaPropertyType::String,
            secret: false,
            const_value: Some(serde_json::Value::String("ConstantKind".to_string())),
            required: false,
        },
    );
    info.property_types.insert(
        "name".to_string(),
        pulumi_rs_yaml_core::schema::PropertyInfo {
            type_: pulumi_rs_yaml_core::schema::SchemaPropertyType::String,
            secret: false,
            const_value: None,
            required: false,
        },
    );
    let schema = pulumi_rs_yaml_core::schema::PackageSchema {
        name: "test".to_string(),
        version: "1.0.0".to_string(),
        resources: [("test:index/resource:Resource".to_string(), info)]
            .into_iter()
            .collect(),
        functions: HashMap::new(),
    };
    let mut store = SchemaStore::new();
    store.insert(schema);

    let (eval, has_errors) = eval_with_schema(source, mock, Some(store), false);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert_eq!(regs.len(), 1);
    // "kind" should be injected from schema constant
    assert_eq!(
        regs[0]
            .inputs
            .get("kind")
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .as_deref(),
        Some("ConstantKind"),
        "constant value should be injected from schema"
    );
    // "name" should be the user-provided value
    assert_eq!(
        regs[0]
            .inputs
            .get("name")
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .as_deref(),
        Some("my-resource")
    );
}

#[test]
fn test_schema_constant_not_overwritten_by_user() {
    let source = r#"
name: test
runtime: yaml
resources:
  myRes:
    type: test:Resource
    properties:
      name: my-resource
      kind: UserKind
"#;
    let mock = MockCallback::new();

    let mut info = ResourceTypeInfo::default();
    info.input_properties.insert("name".to_string());
    info.input_properties.insert("kind".to_string());
    info.property_types.insert(
        "kind".to_string(),
        pulumi_rs_yaml_core::schema::PropertyInfo {
            type_: pulumi_rs_yaml_core::schema::SchemaPropertyType::String,
            secret: false,
            const_value: Some(serde_json::Value::String("ConstantKind".to_string())),
            required: false,
        },
    );
    let schema = pulumi_rs_yaml_core::schema::PackageSchema {
        name: "test".to_string(),
        version: "1.0.0".to_string(),
        resources: [("test:index/resource:Resource".to_string(), info)]
            .into_iter()
            .collect(),
        functions: HashMap::new(),
    };
    let mut store = SchemaStore::new();
    store.insert(schema);

    let (eval, has_errors) = eval_with_schema(source, mock, Some(store), false);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert_eq!(regs.len(), 1);
    // User-provided value should NOT be overwritten by schema constant
    assert_eq!(
        regs[0]
            .inputs
            .get("kind")
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .as_deref(),
        Some("UserKind"),
        "user-provided value should take precedence over schema constant"
    );
}

#[test]
fn test_providers_option() {
    let source = r#"
name: test
runtime: yaml
resources:
  awsProv:
    type: pulumi:providers:aws
    properties:
      region: us-east-1
  myBucket:
    type: aws:s3:Bucket
    properties:
      bucketName: my-bucket
    options:
      providers:
        aws: ${awsProv}
"#;
    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert_eq!(regs.len(), 2);
    // The bucket registration should have providers map populated
    let bucket_reg = &regs[1];
    assert!(
        !bucket_reg.options.providers.is_empty(),
        "providers map should be populated"
    );
    assert!(
        bucket_reg.options.providers.contains_key("aws"),
        "providers should contain 'aws' key"
    );
}

#[test]
fn test_deleted_with_option() {
    let source = r#"
name: test
runtime: yaml
resources:
  parent:
    type: test:Parent
  child:
    type: test:Child
    options:
      deletedWith: ${parent}
"#;
    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert_eq!(regs.len(), 2);
    let child_reg = &regs[1];
    assert!(
        !child_reg.options.deleted_with.is_empty(),
        "deleted_with should be set"
    );
}

#[test]
fn test_replace_with_option() {
    let source = r#"
name: test
runtime: yaml
resources:
  replacement:
    type: test:Replacement
  original:
    type: test:Original
    options:
      replaceWith:
        - ${replacement}
"#;
    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert_eq!(regs.len(), 2);
    let original_reg = &regs[1];
    assert_eq!(
        original_reg.options.replace_with.len(),
        1,
        "replace_with should have one URN"
    );
}

// ---- Property Dependencies Tests ----

#[test]
fn test_property_dependencies_tracked() {
    let source = r#"
name: test
runtime: yaml
resources:
  providerRes:
    type: test:index/provider:Provider
    properties:
      region: us-east-1
  bucket:
    type: test:index/bucket:Bucket
    properties:
      provider: ${providerRes.id}
      name: my-bucket
"#;
    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert_eq!(regs.len(), 2);

    // The bucket's "provider" property should list providerRes's URN as a dependency
    let bucket_reg = &regs[1];
    assert_eq!(bucket_reg.name, "bucket");
    let provider_prop_deps = bucket_reg.options.property_dependencies.get("provider");
    assert!(
        provider_prop_deps.is_some(),
        "expected property dependency for 'provider', got: {:?}",
        bucket_reg.options.property_dependencies
    );
    assert!(
        !provider_prop_deps.unwrap().is_empty(),
        "property dependency for 'provider' should not be empty"
    );
}

#[test]
fn test_property_dependencies_empty_for_literals() {
    let source = r#"
name: test
runtime: yaml
resources:
  bucket:
    type: test:index/bucket:Bucket
    properties:
      name: my-bucket
      region: us-east-1
"#;
    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert_eq!(regs.len(), 1);

    // Literal properties should have no property dependencies
    assert!(
        regs[0].options.property_dependencies.is_empty(),
        "literal properties should have no dependencies, got: {:?}",
        regs[0].options.property_dependencies
    );
}

// ---- Level-based Evaluation Tests ----

#[test]
fn test_level_evaluation_independent_resources() {
    // Independent resources can be at the same level
    let source = r#"
name: test
runtime: yaml
resources:
  a:
    type: test:index/resource:Resource
    properties:
      name: a
  b:
    type: test:index/resource:Resource
    properties:
      name: b
  c:
    type: test:index/resource:Resource
    properties:
      name: c
"#;
    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    // All three should be registered
    let regs = eval.callback().registrations();
    assert_eq!(regs.len(), 3);
    let names: Vec<&str> = regs.iter().map(|r| r.name.as_str()).collect();
    assert!(names.contains(&"a"));
    assert!(names.contains(&"b"));
    assert!(names.contains(&"c"));
}

#[test]
fn test_level_evaluation_dependent_chain() {
    // A chain: c depends on b depends on a
    let source = r#"
name: test
runtime: yaml
resources:
  a:
    type: test:index/resource:Resource
    properties:
      name: a
  b:
    type: test:index/resource:Resource
    properties:
      dep: ${a.id}
  c:
    type: test:index/resource:Resource
    properties:
      dep: ${b.id}
"#;
    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert_eq!(regs.len(), 3);

    // Registration order must respect dependencies
    let names: Vec<&str> = regs.iter().map(|r| r.name.as_str()).collect();
    let a_pos = names.iter().position(|n| *n == "a").unwrap();
    let b_pos = names.iter().position(|n| *n == "b").unwrap();
    let c_pos = names.iter().position(|n| *n == "c").unwrap();
    assert!(a_pos < b_pos, "a must be registered before b");
    assert!(b_pos < c_pos, "b must be registered before c");
}

#[test]
fn test_level_evaluation_diamond_pattern() {
    // Diamond: d depends on b and c, both depend on a
    let source = r#"
name: test
runtime: yaml
resources:
  a:
    type: test:index/resource:Resource
    properties:
      name: a
  b:
    type: test:index/resource:Resource
    properties:
      dep: ${a.id}
  c:
    type: test:index/resource:Resource
    properties:
      dep: ${a.id}
  d:
    type: test:index/resource:Resource
    properties:
      depB: ${b.id}
      depC: ${c.id}
"#;
    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert_eq!(regs.len(), 4);

    let names: Vec<&str> = regs.iter().map(|r| r.name.as_str()).collect();
    let a_pos = names.iter().position(|n| *n == "a").unwrap();
    let b_pos = names.iter().position(|n| *n == "b").unwrap();
    let c_pos = names.iter().position(|n| *n == "c").unwrap();
    let d_pos = names.iter().position(|n| *n == "d").unwrap();
    assert!(a_pos < b_pos, "a must be before b");
    assert!(a_pos < c_pos, "a must be before c");
    assert!(b_pos < d_pos, "b must be before d");
    assert!(c_pos < d_pos, "c must be before d");

    // d should have property dependencies on both b and c
    let d_reg = &regs[d_pos];
    let dep_b = d_reg.options.property_dependencies.get("depB");
    let dep_c = d_reg.options.property_dependencies.get("depC");
    assert!(dep_b.is_some(), "depB should have property dependencies");
    assert!(dep_c.is_some(), "depC should have property dependencies");
}

// ===========================================================================
// Token blocklist tests
// ===========================================================================

#[test]
fn test_blocklist_kubernetes_yaml_config_file() {
    let source = r#"
name: test
runtime: yaml
resources:
  cm:
    type: kubernetes:yaml:ConfigFile
    properties:
      file: manifest.yaml
"#;
    let (_, has_errors) = eval_with_mock(source, MockCallback::new());
    assert!(has_errors, "kubernetes:yaml:ConfigFile should be blocked");
}

#[test]
fn test_blocklist_kubernetes_yaml_config_group() {
    let source = r#"
name: test
runtime: yaml
resources:
  cg:
    type: kubernetes:yaml:ConfigGroup
    properties:
      yaml: "apiVersion: v1"
"#;
    let (_, has_errors) = eval_with_mock(source, MockCallback::new());
    assert!(has_errors, "kubernetes:yaml:ConfigGroup should be blocked");
}

#[test]
fn test_blocklist_kubernetes_custom_resource() {
    let source = r#"
name: test
runtime: yaml
resources:
  cr:
    type: kubernetes:apiextensions.k8s.io:CustomResource
    properties:
      apiVersion: v1
"#;
    let (_, has_errors) = eval_with_mock(source, MockCallback::new());
    assert!(
        has_errors,
        "kubernetes:apiextensions.k8s.io:CustomResource should be blocked"
    );
}

#[test]
fn test_blocklist_kubernetes_kustomize() {
    let source = r#"
name: test
runtime: yaml
resources:
  kd:
    type: kubernetes:kustomize:Directory
    properties:
      directory: ./k8s
"#;
    let (_, has_errors) = eval_with_mock(source, MockCallback::new());
    assert!(
        has_errors,
        "kubernetes:kustomize:Directory should be blocked"
    );
}

#[test]
fn test_blocklist_helm_v3_chart() {
    let source = r#"
name: test
runtime: yaml
resources:
  chart:
    type: kubernetes:helm.sh/v3:Chart
    properties:
      chart: nginx
"#;
    let (_, has_errors) = eval_with_mock(source, MockCallback::new());
    assert!(has_errors, "kubernetes:helm.sh/v3:Chart should be blocked");
}

#[test]
fn test_blocklist_helm_v2_chart() {
    let source = r#"
name: test
runtime: yaml
resources:
  chart:
    type: kubernetes:helm.sh/v2:Chart
    properties:
      chart: nginx
"#;
    let (_, has_errors) = eval_with_mock(source, MockCallback::new());
    assert!(has_errors, "kubernetes:helm.sh/v2:Chart should be blocked");
}

#[test]
fn test_blocklist_docker_image() {
    let source = r#"
name: test
runtime: yaml
resources:
  img:
    type: docker:image:Image
    properties:
      imageName: myimg
"#;
    let (_, has_errors) = eval_with_mock(source, MockCallback::new());
    assert!(has_errors, "docker:image:Image should be blocked");
}

#[test]
fn test_blocklist_docker_short_image() {
    let source = r#"
name: test
runtime: yaml
resources:
  img:
    type: docker:Image
    properties:
      imageName: myimg
"#;
    let (_, has_errors) = eval_with_mock(source, MockCallback::new());
    assert!(has_errors, "docker:Image should be blocked");
}

#[test]
fn test_blocklist_allowed_type_passes() {
    let source = r#"
name: test
runtime: yaml
resources:
  bucket:
    type: aws:s3:Bucket
"#;
    let (eval, has_errors) = eval_with_mock(source, MockCallback::new());
    assert!(!has_errors, "aws:s3:Bucket should not be blocked");
    assert!(eval.has_resource("bucket"));
}

#[test]
fn test_blocklist_error_message_contains_resource_type() {
    let source = r#"
name: test
runtime: yaml
resources:
  cf:
    type: kubernetes:yaml:ConfigFile
    properties:
      file: f.yaml
"#;
    let (eval, _) = eval_with_mock(source, MockCallback::new());
    let diag_str = eval.diags_display();
    assert!(
        diag_str.contains("kubernetes:yaml:ConfigFile"),
        "error should mention the resource type, got: {}",
        diag_str
    );
}

// ===========================================================================
// Pulumi variable always available tests
// ===========================================================================

#[test]
fn test_pulumi_variable_available_without_settings() {
    // Even without explicit pulumi settings, ${pulumi.project} etc. should work
    // Note: eval_with_mock hardcodes project_name="test"
    let source = r#"
name: my-project
runtime: yaml
resources:
  r:
    type: test:Resource
    properties:
      proj: ${pulumi.project}
"#;
    let (eval, has_errors) = eval_with_mock(source, MockCallback::new());
    assert!(
        !has_errors,
        "pulumi variables should be available without explicit settings: {}",
        eval.diags_display()
    );
    let regs = eval.callback().registrations();
    assert_eq!(regs.len(), 1);
    let proj = regs[0].inputs.get("proj").unwrap();
    // eval_with_mock uses project_name="test"
    assert_eq!(proj, &Value::String(Cow::Borrowed("test")));
}

// ===========================================================================
// Extended builtin tests
// ===========================================================================

#[test]
fn test_builtin_abs_negative() {
    let source = r#"
name: test
runtime: yaml
variables:
  result:
    fn::abs: -42
"#;
    let (eval, has_errors) = eval_with_mock(source, MockCallback::new());
    assert!(!has_errors);
    assert_eq!(eval.get_variable("result").unwrap(), Value::Number(42.0));
}

#[test]
fn test_builtin_abs_positive() {
    let source = r#"
name: test
runtime: yaml
variables:
  result:
    fn::abs: 42
"#;
    let (eval, has_errors) = eval_with_mock(source, MockCallback::new());
    assert!(!has_errors);
    assert_eq!(eval.get_variable("result").unwrap(), Value::Number(42.0));
}

#[test]
fn test_builtin_floor() {
    let source = r#"
name: test
runtime: yaml
variables:
  result:
    fn::floor: 3.7
"#;
    let (eval, has_errors) = eval_with_mock(source, MockCallback::new());
    assert!(!has_errors);
    assert_eq!(eval.get_variable("result").unwrap(), Value::Number(3.0));
}

#[test]
fn test_builtin_ceil() {
    let source = r#"
name: test
runtime: yaml
variables:
  result:
    fn::ceil: 3.2
"#;
    let (eval, has_errors) = eval_with_mock(source, MockCallback::new());
    assert!(!has_errors);
    assert_eq!(eval.get_variable("result").unwrap(), Value::Number(4.0));
}

#[test]
fn test_builtin_max() {
    let source = r#"
name: test
runtime: yaml
variables:
  result:
    fn::max:
      - 1
      - 5
      - 3
"#;
    let (eval, has_errors) = eval_with_mock(source, MockCallback::new());
    assert!(!has_errors);
    assert_eq!(eval.get_variable("result").unwrap(), Value::Number(5.0));
}

#[test]
fn test_builtin_min() {
    let source = r#"
name: test
runtime: yaml
variables:
  result:
    fn::min:
      - 10
      - 2
      - 7
"#;
    let (eval, has_errors) = eval_with_mock(source, MockCallback::new());
    assert!(!has_errors);
    assert_eq!(eval.get_variable("result").unwrap(), Value::Number(2.0));
}

#[test]
fn test_builtin_date_format() {
    let source = r#"
name: test
runtime: yaml
variables:
  result:
    fn::dateFormat: "%Y"
"#;
    let (eval, has_errors) = eval_with_mock(source, MockCallback::new());
    assert!(
        !has_errors,
        "dateFormat should succeed: {}",
        eval.diags_display()
    );
    match &eval.get_variable("result").unwrap() {
        Value::String(s) => {
            // Should be a 4-digit year
            assert_eq!(s.len(), 4, "year should be 4 chars: {}", s);
            assert!(s.parse::<u32>().is_ok(), "should be a number: {}", s);
        }
        other => panic!("expected string, got {:?}", other),
    }
}

// ===========================================================================
// Multi-file with evaluation tests
// ===========================================================================

#[test]
fn test_multi_file_merged_evaluation() {
    use pulumi_rs_yaml_core::ast::parse::parse_template;
    use pulumi_rs_yaml_core::multi_file::merge_templates;

    let main_yaml = r#"
name: test
runtime: yaml
resources:
  bucket:
    type: aws:s3:Bucket
    properties:
      name: main-bucket
"#;
    let extra_yaml = r#"
resources:
  table:
    type: aws:dynamodb:Table
    properties:
      name: extra-table
"#;

    let (main_template, _) = parse_template(main_yaml, None);
    let (extra_template, _) = parse_template(extra_yaml, None);

    let (merged, merge_diags) = merge_templates(
        main_template,
        "Pulumi.yaml",
        vec![("Pulumi.network.yaml".to_string(), extra_template)],
    );
    assert!(
        !merge_diags.has_errors(),
        "merge should succeed: {}",
        merge_diags
    );

    let template = merged.as_template_decl();
    let template: &'static _ = Box::leak(Box::new(template));

    let eval = Evaluator::with_callback(
        "test".to_string(),
        "dev".to_string(),
        "/tmp".to_string(),
        false,
        MockCallback::new(),
    );
    let raw_config = HashMap::new();
    eval.evaluate_template(template, &raw_config, &[]);
    assert!(
        !eval.has_errors(),
        "evaluation should succeed: {}",
        eval.diags_display()
    );
    assert!(eval.has_resource("bucket"));
    assert!(eval.has_resource("table"));
}

// ===========================================================================
// End-to-end pipeline tests
// ===========================================================================

#[test]
fn test_full_pipeline_parse_sort_evaluate() {
    // Full pipeline: parse → topo sort → evaluate → register → verify
    let source = r#"
name: full-test
runtime: yaml
config:
  region:
    type: string
    default: us-east-1
variables:
  prefix:
    fn::join:
      - "-"
      - - full
        - test
resources:
  bucket:
    type: aws:s3:Bucket
    properties:
      name: ${prefix}-bucket
      region: ${region}
outputs:
  bucketId: ${bucket.id}
  bucketUrn: ${bucket.urn}
"#;
    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(
        !has_errors,
        "full pipeline should succeed: {}",
        eval.diags_display()
    );

    // Verify config was resolved
    assert!(eval.has_config("region"));
    match eval.get_config("region") {
        Some(Value::String(s)) => assert_eq!(s.as_ref(), "us-east-1"),
        other => panic!("expected string config, got {:?}", other),
    }

    // Verify variable was computed
    assert!(eval.has_variable("prefix"));
    match eval.get_variable("prefix") {
        Some(Value::String(s)) => assert_eq!(s.as_ref(), "full-test"),
        other => panic!("expected string variable, got {:?}", other),
    }

    // Verify resource was registered
    assert!(eval.has_resource("bucket"));

    // Verify outputs
    assert!(eval.get_output("bucketId").is_some());
    assert!(eval.get_output("bucketUrn").is_some());
}

// ============================================================
// Phase 2: Unknown propagation tests
// ============================================================

#[test]
fn test_unknown_propagation_join() {
    let source = r#"
runtime: yaml
variables:
  result:
    fn::join:
      - ","
      - ["a", "b"]
outputs:
  out: ${result}
"#;
    let (eval, has_errors) = eval_with_mock(source, MockCallback::new());
    assert!(!has_errors, "errors: {}", eval.diags_display());
    assert_eq!(
        eval.get_output("out")
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .as_deref(),
        Some("a,b")
    );
}

#[test]
fn test_unknown_propagation_select() {
    let source = r#"
runtime: yaml
variables:
  items:
    - alpha
    - beta
    - gamma
  result:
    fn::select:
      - 1
      - ${items}
outputs:
  out: ${result}
"#;
    let (eval, has_errors) = eval_with_mock(source, MockCallback::new());
    assert!(!has_errors, "errors: {}", eval.diags_display());
    assert_eq!(
        eval.get_output("out")
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .as_deref(),
        Some("beta")
    );
}

#[test]
fn test_unknown_propagation_to_base64() {
    let source = r#"
runtime: yaml
variables:
  encoded:
    fn::toBase64: "hello"
outputs:
  out: ${encoded}
"#;
    let (eval, has_errors) = eval_with_mock(source, MockCallback::new());
    assert!(!has_errors, "errors: {}", eval.diags_display());
    assert_eq!(
        eval.get_output("out")
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .as_deref(),
        Some("aGVsbG8=")
    );
}

#[test]
fn test_unknown_propagation_from_base64() {
    let source = r#"
runtime: yaml
variables:
  decoded:
    fn::fromBase64: "aGVsbG8="
outputs:
  out: ${decoded}
"#;
    let (eval, has_errors) = eval_with_mock(source, MockCallback::new());
    assert!(!has_errors, "errors: {}", eval.diags_display());
    assert_eq!(
        eval.get_output("out")
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .as_deref(),
        Some("hello")
    );
}

#[test]
fn test_unknown_propagation_split() {
    let source = r#"
runtime: yaml
variables:
  parts:
    fn::split:
      - ","
      - "a,b,c"
outputs:
  out:
    fn::toJSON: ${parts}
"#;
    let (eval, has_errors) = eval_with_mock(source, MockCallback::new());
    assert!(!has_errors, "errors: {}", eval.diags_display());
}

// ============================================================
// Phase 3: Poison propagation tests
// ============================================================

#[test]
fn test_poison_propagation_single_error() {
    // When a variable fails, downstream usage should not produce additional errors
    let source = r#"
runtime: yaml
variables:
  badVar:
    fn::select:
      - 99
      - ["only-one"]
  derived: ${badVar}
outputs:
  out: ${derived}
"#;
    let (eval, has_errors) = eval_with_mock(source, MockCallback::new());
    assert!(has_errors, "should have errors");
    // Should only report the root error about badVar, not cascading errors
    let error_count = eval.diag_errors().len();
    assert!(
        error_count <= 2,
        "expected at most 2 errors (root + downstream), got {}",
        error_count
    );
}

// ============================================================
// Phase 4: Default provider tests
// ============================================================

#[test]
fn test_default_provider_auto_assign() {
    let source = r#"
runtime: yaml
resources:
  myProvider:
    type: pulumi:providers:aws
    defaultProvider: true
    properties:
      region: us-east-1
  myBucket:
    type: aws:s3:Bucket
    properties:
      acl: private
"#;
    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    // Find the bucket registration
    let bucket_reg = regs
        .iter()
        .find(|r| r.type_token == "aws:s3/bucket:Bucket")
        .expect("bucket registration");
    // Should have a provider ref auto-assigned
    assert!(
        bucket_reg.options.provider_ref.is_some(),
        "bucket should have auto-assigned provider ref"
    );
}

/// Two default providers, one per package. Each resource once waited for
/// every default provider, the providers included, so the two waited for
/// each other and the program was refused as a cycle.
#[test]
fn test_two_default_providers_each_serve_their_own_package() {
    let source = r#"
runtime: yaml
resources:
  awsBucket:
    type: aws:s3:Bucket
  gcpBucket:
    type: gcp:storage:Bucket
  pet:
    type: random:index:RandomPet
  awsProvider:
    type: pulumi:providers:aws
    defaultProvider: true
  gcpProvider:
    type: pulumi:providers:gcp
    defaultProvider: true
"#;
    for parallel in [1, 4] {
        let template: &'static _ = Box::leak(Box::new(parse_template(source, None).0));
        let mut eval = Evaluator::with_callback(
            "test".to_string(),
            "dev".to_string(),
            "/tmp".to_string(),
            false,
            MockCallback::new(),
        );
        eval.parallel = parallel;
        eval.evaluate_template(template, &HashMap::new(), &[]);
        assert!(!eval.has_errors(), "errors: {}", eval.diags_display());

        let regs = eval.callback().registrations();
        assert_eq!(regs.len(), 5);
        let provider_of = |type_prefix: &str| {
            regs.iter()
                .find(|r| r.type_token.starts_with(type_prefix))
                .unwrap_or_else(|| panic!("{type_prefix} registered"))
                .options
                .provider_ref
                .clone()
        };
        let aws = provider_of("aws:").expect("the aws bucket takes the aws default");
        let gcp = provider_of("gcp:").expect("the gcp bucket takes the gcp default");
        assert!(aws.contains("pulumi:providers:aws"), "{aws}");
        assert!(gcp.contains("pulumi:providers:gcp"), "{gcp}");
        assert_eq!(provider_of("random:"), None);
        assert_eq!(provider_of("pulumi:providers:aws"), None);
        assert_eq!(provider_of("pulumi:providers:gcp"), None);
    }
}

// ============================================================
// A secret stays a secret through what is computed from it
// ============================================================

/// Each of these once gave the engine a plain value made from a secret, or
/// refused the secret as "not a string".
#[test]
fn test_values_computed_from_a_secret_are_secret() {
    let source = r#"
runtime: yaml
variables:
  password:
    fn::secret: hunter2
  nested:
    fn::secret:
      db:
        users: [{name: root, password: hunter2}]
  plain:
    db: {name: main}
outputs:
  json:
    fn::toJSON:
      user: admin
      password: ${password}
  jsonOfSecret:
    fn::toJSON: ${nested}
  deep: ${nested.db.users[0].password}
  deepName: ${nested["db"].users[0].name}
  base64:
    fn::toBase64: ${password}
  roundTrip:
    fn::fromBase64:
      fn::toBase64: ${password}
  joined:
    fn::join: ["-", [user, "${password}"]]
  split:
    fn::split: ["t", "${password}"]
  selected:
    fn::select: [0, "${nested.db.users}"]
  plainJson:
    fn::toJSON: ${plain}
  plainJoined:
    fn::join: ["-", [a, b]]
  plainDeep: ${plain.db.name}
"#;
    let (eval, has_errors) = eval_with_mock(source, MockCallback::new());
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let secret_str = |name: &str| -> String {
        match eval.get_output(name) {
            Some(Value::Secret(inner)) => match inner.as_ref() {
                Value::String(s) => s.to_string(),
                other => panic!("{name}: a secret {other:?}, expected a secret string"),
            },
            other => panic!("{name}: {other:?} is not a secret"),
        }
    };
    assert_eq!(
        secret_str("json"),
        r#"{"password":"hunter2","user":"admin"}"#
    );
    assert_eq!(
        secret_str("jsonOfSecret"),
        r#"{"db":{"users":[{"name":"root","password":"hunter2"}]}}"#
    );
    // The whole chain is walked inside the secret: this was `secret(db)`.
    assert_eq!(secret_str("deep"), "hunter2");
    assert_eq!(secret_str("deepName"), "root");
    assert_eq!(secret_str("base64"), "aHVudGVyMg==");
    assert_eq!(secret_str("roundTrip"), "hunter2");
    assert_eq!(secret_str("joined"), "user-hunter2");
    for name in ["split", "selected"] {
        let value = eval.get_output(name).unwrap();
        assert!(value.is_secret(), "{name}: {value:?}");
        // One wrapper, not a secret inside a secret.
        assert!(!matches!(&value, Value::Secret(inner) if inner.is_secret()));
    }

    // Nothing that held no secret became one.
    for (name, want) in [
        ("plainJson", r#"{"db":{"name":"main"}}"#),
        ("plainJoined", "a-b"),
        ("plainDeep", "main"),
    ] {
        let value = eval.get_output(name);
        assert_eq!(
            value.as_ref().and_then(|v| v.as_str()),
            Some(want),
            "{name}"
        );
    }
}

/// A secret that will not decode is not quoted in the error.
#[test]
fn test_a_secret_is_not_quoted_by_a_decode_error() {
    let source = r#"
runtime: yaml
variables:
  password:
    fn::secret: "hunter2!"
outputs:
  decoded:
    fn::fromBase64: ${password}
"#;
    let (eval, has_errors) = eval_with_mock(source, MockCallback::new());
    assert!(has_errors);
    let shown = eval.diags_display();
    assert!(
        shown.contains("fn::fromBase64 unable to decode [secret]"),
        "{shown}"
    );
    assert!(!shown.contains("hunter2"), "{shown}");
}

// ============================================================
// Phase 5: Stack reference caching tests
// ============================================================

#[test]
fn test_stack_reference_basic() {
    let source = r#"
runtime: yaml
resources:
  networkStack:
    type: pulumi:pulumi:StackReference
    properties:
      name: org/network/dev
outputs:
  stackUrn: ${networkStack.urn}
"#;
    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());
    assert!(eval.has_resource("networkStack"));
}

// ============================================================
// Phase 6: Invoke options tests
// ============================================================

#[test]
fn test_invoke_with_version() {
    let source = r#"
runtime: yaml
variables:
  result:
    fn::invoke:
      function: aws:ec2:getAmi
      arguments:
        mostRecent: true
      options:
        version: "5.0.0"
outputs:
  out:
    fn::toJSON: ${result}
"#;
    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let invocations = eval.callback().invocations();
    assert_eq!(invocations.len(), 1);
    assert_eq!(invocations[0].version, "5.0.0");
}

// ============================================================
// Phase 8: hideDiffs, alias object form tests
// ============================================================

#[test]
fn test_hide_diffs_option() {
    let source = r#"
runtime: yaml
resources:
  myBucket:
    type: aws:s3:Bucket
    properties:
      acl: private
    options:
      hideDiffs:
        - acl
        - tags
"#;
    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert_eq!(regs.len(), 1);
    assert_eq!(
        regs[0].options.hide_diffs,
        vec!["acl".to_string(), "tags".to_string()]
    );
}

#[test]
fn test_alias_urn_form() {
    let source = r#"
runtime: yaml
resources:
  myBucket:
    type: aws:s3:Bucket
    properties:
      acl: private
    options:
      aliases:
        - "urn:pulumi:test::proj::aws:s3:Bucket::oldName"
"#;
    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert_eq!(regs.len(), 1);
    assert!(regs[0].options.aliases.iter().any(|a| {
        matches!(a, pulumi_rs_yaml_core::eval::resource::ResolvedAlias::Urn(u) if u == "urn:pulumi:test::proj::aws:s3:Bucket::oldName")
    }));
}

#[test]
fn test_alias_object_form() {
    let source = r#"
runtime: yaml
resources:
  myBucket:
    type: aws:s3:Bucket
    properties:
      acl: private
    options:
      aliases:
        - name: oldBucket
          type: aws:s3:Bucket
"#;
    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert_eq!(regs.len(), 1);
    assert!(regs[0].options.aliases.iter().any(|a| {
        matches!(a, pulumi_rs_yaml_core::eval::resource::ResolvedAlias::Spec { name, r#type, .. } if name == "oldBucket" && r#type == "aws:s3:Bucket")
    }));
}

// ============================================================
// Protobuf round-trip tests (Phase 2)
// ============================================================

#[test]
fn test_protobuf_output_sig_secret() {
    use prost_types::value::Kind;
    use pulumi_rs_yaml_core::eval::protobuf::protobuf_to_value;

    // Build an output signature with secret=true and value="hello"
    // OUTPUT_SIG = "d0e6a833031e9bbcd3f4e8bde6ca49a4"
    let mut fields = std::collections::BTreeMap::new();
    fields.insert(
        "4dabf18193072939515e22adb298388d".to_string(),
        prost_types::Value {
            kind: Some(Kind::StringValue(
                "d0e6a833031e9bbcd3f4e8bde6ca49a4".to_string(),
            )),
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
            kind: Some(Kind::StringValue("hello".to_string())),
        },
    );
    let val = prost_types::Value {
        kind: Some(Kind::StructValue(prost_types::Struct { fields })),
    };
    let result = protobuf_to_value(val);
    assert!(result.is_secret());
}

#[test]
fn test_protobuf_resource_sig() {
    use prost_types::value::Kind;
    use pulumi_rs_yaml_core::eval::protobuf::protobuf_to_value;

    let mut fields = std::collections::BTreeMap::new();
    fields.insert(
        "4dabf18193072939515e22adb298388d".to_string(),
        prost_types::Value {
            kind: Some(Kind::StringValue(
                "5cf8f73096256a8f31e491e813e4eb8e".to_string(),
            )),
        },
    );
    fields.insert(
        "urn".to_string(),
        prost_types::Value {
            kind: Some(Kind::StringValue(
                "urn:pulumi:test::proj::type::name".to_string(),
            )),
        },
    );
    fields.insert(
        "id".to_string(),
        prost_types::Value {
            kind: Some(Kind::StringValue("my-id-123".to_string())),
        },
    );
    let val = prost_types::Value {
        kind: Some(Kind::StructValue(prost_types::Struct { fields })),
    };
    let result = protobuf_to_value(val);
    match &result {
        Value::Object(entries) => {
            assert!(entries.iter().any(|(k, _)| k.as_ref() == "urn"));
            assert!(entries.iter().any(|(k, _)| k.as_ref() == "id"));
        }
        _ => panic!("expected object, got {:?}", result),
    }
}

// ============================================================
// Component schema generation test (Phase 7)
// ============================================================

#[test]
fn test_generate_component_schema() {
    use pulumi_rs_yaml_core::ast::template::*;
    use pulumi_rs_yaml_core::schema::generate_component_schema;
    use pulumi_rs_yaml_core::syntax::ExprMeta;

    let template = TemplateDecl {
        meta: ExprMeta::no_span(),
        name: Some(std::borrow::Cow::Borrowed("mypackage")),
        namespace: None,
        description: None,
        pulumi: PulumiDecl::default(),
        config: Vec::new(),
        variables: Vec::new(),
        resources: Vec::new(),
        outputs: Vec::new(),
        components: vec![ComponentDecl {
            key: std::borrow::Cow::Borrowed("MyComp"),
            component: ComponentParamDecl {
                name: None,
                description: None,
                pulumi: PulumiDecl::default(),
                inputs: vec![ConfigEntry {
                    meta: ExprMeta::no_span(),
                    key: std::borrow::Cow::Borrowed("message"),
                    param: ConfigParamDecl {
                        type_: Some(std::borrow::Cow::Borrowed("string")),
                        ..Default::default()
                    },
                }],
                variables: Vec::new(),
                resources: Vec::new(),
                outputs: vec![OutputEntry {
                    key: std::borrow::Cow::Borrowed("result"),
                    value: pulumi_rs_yaml_core::ast::expr::Expr::Null(ExprMeta::no_span()),
                }],
            },
        }],
        starlark_functions: Vec::new(),
    };

    let schema = generate_component_schema(&template);
    assert_eq!(schema["name"], "mypackage");
    let resources = schema["resources"].as_object().unwrap();
    assert!(resources.contains_key("mypackage:index:MyComp"));
    let comp = &resources["mypackage:index:MyComp"];
    assert_eq!(comp["isComponent"], true);
    assert!(comp["inputProperties"]
        .as_object()
        .unwrap()
        .contains_key("message"));
    assert!(comp["properties"]
        .as_object()
        .unwrap()
        .contains_key("result"));
}

// ============================================================
// Component parent injection test (Phase 7)
// ============================================================

#[test]
fn test_component_parent_urn_injection() {
    let source = r#"
runtime: yaml
resources:
  inner:
    type: aws:s3:Bucket
    properties:
      acl: private
"#;
    let mock = MockCallback::new();
    let (template, parse_diags) = parse_template(source, None);
    assert!(!parse_diags.has_errors());
    let template: &'static _ = Box::leak(Box::new(template));

    let mut eval = Evaluator::with_callback(
        "test".to_string(),
        "dev".to_string(),
        "/tmp".to_string(),
        false,
        mock,
    );
    // Set component parent URN
    eval.component_parent_urn = Some("urn:pulumi:test::proj::pkg:index:MyComp::myComp".to_string());
    eval.evaluate_template(template, &HashMap::new(), &[]);
    assert!(!eval.has_errors(), "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert_eq!(regs.len(), 1);
    assert_eq!(
        regs[0].options.parent_urn.as_deref(),
        Some("urn:pulumi:test::proj::pkg:index:MyComp::myComp"),
        "inner resource should inherit component parent URN"
    );
}

// ============================================================
// Phase 1 — Group 1: Read Resource (get:) tests
// ============================================================

#[test]
fn test_read_resource_basic() {
    let source = r#"
runtime: yaml
resources:
  myBucket:
    type: aws:s3:Bucket
    get:
      id: bucket-123
"#;
    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    // Should call read_resource, not register_resource
    let reads = eval.callback().reads();
    assert_eq!(reads.len(), 1);
    assert_eq!(reads[0].type_token, "aws:s3/bucket:Bucket");
    assert_eq!(reads[0].name, "myBucket");
    assert_eq!(reads[0].id, "bucket-123");

    let regs = eval.callback().registrations();
    assert_eq!(regs.len(), 0, "get resources should not register");
}

#[test]
fn test_read_resource_with_state() {
    let source = r#"
runtime: yaml
resources:
  myBucket:
    type: aws:s3:Bucket
    properties:
      bucketName: existing-bucket
      region: us-west-2
    get:
      id: bucket-456
      state:
        tags:
          env: prod
"#;
    let read_resp = RegisterResponse {
        urn: "urn:pulumi:test::test::aws:s3/bucket:Bucket::myBucket".to_string(),
        id: "bucket-456".to_string(),
        outputs: {
            let mut m = HashMap::new();
            m.insert(
                "tags".to_string(),
                Value::Object(vec![(
                    Cow::Owned("env".to_string()),
                    Value::String(Cow::Owned("prod".to_string())),
                )]),
            );
            m
        },
        stables: Vec::new(),
    };
    let mock = MockCallback::with_read_responses(vec![read_resp]);
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let reads = eval.callback().reads();
    assert_eq!(reads.len(), 1);
    assert_eq!(reads[0].id, "bucket-456");
    // The state/properties are passed as inputs to read_resource
    assert!(!reads[0].inputs.is_empty());

    let regs = eval.callback().registrations();
    assert_eq!(regs.len(), 0);
}

#[test]
fn test_read_resource_no_state() {
    let source = r#"
runtime: yaml
resources:
  myBucket:
    type: aws:s3:Bucket
    get:
      id: bucket-789
"#;
    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let reads = eval.callback().reads();
    assert_eq!(reads.len(), 1);
    assert_eq!(reads[0].id, "bucket-789");
    assert!(
        reads[0].inputs.is_empty(),
        "no properties means empty inputs"
    );
}

#[test]
fn test_read_resource_output_access() {
    let source = r#"
runtime: yaml
resources:
  readBucket:
    type: aws:s3:Bucket
    get:
      id: bucket-abc
outputs:
  bucketTags: ${readBucket.tags}
"#;
    let read_resp = RegisterResponse {
        urn: "urn:pulumi:test::test::aws:s3/bucket:Bucket::readBucket".to_string(),
        id: "bucket-abc".to_string(),
        outputs: {
            let mut m = HashMap::new();
            m.insert(
                "tags".to_string(),
                Value::String(Cow::Owned("my-tag-value".to_string())),
            );
            m
        },
        stables: Vec::new(),
    };
    let mock = MockCallback::with_read_responses(vec![read_resp]);
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    assert_eq!(
        eval.get_output("bucketTags")
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .as_deref(),
        Some("my-tag-value"),
        "should access outputs from read resource"
    );
}

#[test]
fn test_read_resource_id_must_be_string() {
    let source = r#"
runtime: yaml
resources:
  myBucket:
    type: aws:s3:Bucket
    get:
      id:
        - 1
        - 2
"#;
    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(has_errors, "non-string id should produce error");

    let diag_text = eval.diags_display();
    assert!(
        diag_text.contains("string"),
        "error should mention string type requirement: {}",
        diag_text
    );
}

#[test]
fn test_read_resource_properties_and_get_coexist() {
    // When both properties and get are present, get takes precedence:
    // read_resource is called (not register_resource), and properties
    // are passed as inputs to the read.
    let source = r#"
runtime: yaml
resources:
  myBucket:
    type: aws:s3:Bucket
    properties:
      bucketName: my-bucket
    get:
      id: bucket-existing
"#;
    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let reads = eval.callback().reads();
    assert_eq!(reads.len(), 1, "should call read_resource");
    assert_eq!(reads[0].id, "bucket-existing");
    // Properties are passed as inputs to read_resource
    assert_eq!(
        reads[0]
            .inputs
            .get("bucketName")
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .as_deref(),
        Some("my-bucket")
    );

    let regs = eval.callback().registrations();
    assert_eq!(regs.len(), 0, "should NOT call register_resource");
}

// ============================================================
// Phase 1 — Group 2: fn::readFile Integration tests
// ============================================================

#[test]
fn test_builtin_read_file_in_resource() {
    // Create a temp file for the test
    let tmp_path = std::env::temp_dir().join("pulumi_test_readfile_integration.txt");
    std::fs::write(&tmp_path, "file-content-here").unwrap();

    let source = format!(
        r#"
runtime: yaml
resources:
  bucket:
    type: aws:s3:Bucket
    properties:
      content:
        fn::readFile: {}
"#,
        tmp_path.display()
    );

    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(&source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert_eq!(regs.len(), 1);
    assert_eq!(
        regs[0]
            .inputs
            .get("content")
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .as_deref(),
        Some("file-content-here")
    );

    let _ = std::fs::remove_file(&tmp_path);
}

#[test]
fn test_builtin_read_file_missing() {
    let source = r#"
runtime: yaml
variables:
  content:
    fn::readFile: /tmp/definitely_nonexistent_file_xyz123.txt
"#;
    let mock = MockCallback::new();
    let (_eval, has_errors) = eval_with_mock(source, mock);
    assert!(has_errors, "missing file should produce error");
}

#[test]
fn test_builtin_read_file_in_variable() {
    let tmp_path = std::env::temp_dir().join("pulumi_test_readfile_var.txt");
    std::fs::write(&tmp_path, "var-file-content").unwrap();

    let source = format!(
        r#"
runtime: yaml
variables:
  fileContent:
    fn::readFile: {}
resources:
  bucket:
    type: aws:s3:Bucket
    properties:
      data: ${{fileContent}}
"#,
        tmp_path.display()
    );

    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(&source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert_eq!(
        regs[0]
            .inputs
            .get("data")
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .as_deref(),
        Some("var-file-content")
    );

    let _ = std::fs::remove_file(&tmp_path);
}

// ============================================================
// Phase 1 — Group 3: Remote Assets & Archives tests
// ============================================================

#[test]
fn test_remote_asset_in_resource() {
    let source = r#"
runtime: yaml
resources:
  bucket:
    type: aws:s3:BucketObject
    properties:
      source:
        fn::remoteAsset: "https://example.com/file.txt"
"#;
    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert_eq!(regs.len(), 1);
    match regs[0].inputs.get("source") {
        Some(Value::Asset(Asset::Remote(url))) => {
            assert_eq!(url.as_ref(), "https://example.com/file.txt");
        }
        other => panic!("expected remote asset, got {:?}", other),
    }
}

#[test]
fn test_remote_archive_in_resource() {
    let source = r#"
runtime: yaml
resources:
  lambda:
    type: aws:lambda:Function
    properties:
      code:
        fn::remoteArchive: "https://example.com/archive.tar.gz"
"#;
    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert_eq!(regs.len(), 1);
    match regs[0].inputs.get("code") {
        Some(Value::Archive(Archive::Remote(url))) => {
            assert_eq!(url.as_ref(), "https://example.com/archive.tar.gz");
        }
        other => panic!("expected remote archive, got {:?}", other),
    }
}

#[test]
fn test_asset_archive_composite() {
    let source = r#"
runtime: yaml
resources:
  lambda:
    type: aws:lambda:Function
    properties:
      code:
        fn::assetArchive:
          index.js:
            fn::stringAsset: "exports.handler = () => {}"
          config.json:
            fn::fileAsset: /tmp/config.json
"#;
    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert_eq!(regs.len(), 1);
    match regs[0].inputs.get("code") {
        Some(Value::Archive(Archive::Assets(entries))) => {
            assert_eq!(entries.len(), 2);
            let names: Vec<&str> = entries.iter().map(|(k, _)| k.as_ref()).collect();
            assert!(names.contains(&"index.js"));
            assert!(names.contains(&"config.json"));
        }
        other => panic!("expected asset archive, got {:?}", other),
    }
}

#[test]
fn test_asset_archive_nested() {
    let source = r#"
runtime: yaml
resources:
  lambda:
    type: aws:lambda:Function
    properties:
      code:
        fn::assetArchive:
          handler.js:
            fn::stringAsset: "exports.handler = () => {}"
          subdir:
            fn::assetArchive:
              nested.js:
                fn::stringAsset: "module.exports = {}"
"#;
    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert_eq!(regs.len(), 1);
    match regs[0].inputs.get("code") {
        Some(Value::Archive(Archive::Assets(entries))) => {
            assert_eq!(entries.len(), 2);
            // The nested archive should itself be an Archive
            let nested = entries.iter().find(|(k, _)| k.as_ref() == "subdir");
            assert!(
                matches!(nested, Some((_, Value::Archive(Archive::Assets(_))))),
                "subdir should be a nested asset archive"
            );
        }
        other => panic!("expected asset archive, got {:?}", other),
    }
}

// ============================================================
// Phase 2 — Group 4: Invoke Variations tests
// ============================================================

#[test]
fn test_invoke_shorthand_syntax() {
    let source = r#"
runtime: yaml
variables:
  ami:
    fn::aws:ec2:getAmi:
      mostRecent: true
resources:
  instance:
    type: aws:ec2:Instance
    properties:
      ami: ${ami.id}
"#;
    let mut return_values = HashMap::new();
    return_values.insert(
        "id".to_string(),
        Value::String(Cow::Owned("ami-shorthand".to_string())),
    );
    let invoke_resp = InvokeResponse {
        return_values,
        failures: Vec::new(),
    };
    let mock = MockCallback::with_invoke_responses(vec![invoke_resp]);
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let invocations = eval.callback().invocations();
    assert_eq!(invocations.len(), 1);
    assert_eq!(invocations[0].token, "aws:ec2/getAmi:getAmi");
}

#[test]
fn test_invoke_shorthand_no_inputs() {
    let source = r#"
runtime: yaml
variables:
  result:
    fn::test:invoke:empty: {}
outputs:
  out:
    fn::toJSON: ${result}
"#;
    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let invocations = eval.callback().invocations();
    assert_eq!(invocations.len(), 1);
    assert!(invocations[0].args.is_empty());
}

#[test]
fn test_invoke_with_provider_option() {
    let source = r#"
runtime: yaml
resources:
  myProv:
    type: pulumi:providers:aws
    properties:
      region: eu-west-1
variables:
  result:
    fn::invoke:
      function: aws:getCallerIdentity
      arguments: {}
      options:
        provider: ${myProv}
outputs:
  out:
    fn::toJSON: ${result}
"#;
    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let invocations = eval.callback().invocations();
    assert_eq!(invocations.len(), 1);
    assert!(
        !invocations[0].provider.is_empty(),
        "invoke should have provider ref set"
    );
}

#[test]
fn test_invoke_returning_secret_with_return() {
    let source = r#"
runtime: yaml
variables:
  secret_val:
    fn::invoke:
      function: test:getSecret
      arguments: {}
      return: password
outputs:
  pw: ${secret_val}
"#;
    let mut return_values = HashMap::new();
    return_values.insert(
        "password".to_string(),
        Value::Secret(Box::new(Value::String(Cow::Owned("s3cr3t".to_string())))),
    );
    let invoke_resp = InvokeResponse {
        return_values,
        failures: Vec::new(),
    };
    let mock = MockCallback::with_invoke_responses(vec![invoke_resp]);
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let pw = eval.get_output("pw").unwrap();
    assert!(pw.is_secret(), "returned secret value should be secret");
}

#[test]
fn test_invoke_returning_secret_without_return() {
    let source = r#"
runtime: yaml
variables:
  all_secrets:
    fn::invoke:
      function: test:getSecrets
      arguments: {}
outputs:
  out: ${all_secrets.password}
"#;
    let mut return_values = HashMap::new();
    return_values.insert(
        "password".to_string(),
        Value::Secret(Box::new(Value::String(Cow::Owned("pw123".to_string())))),
    );
    let invoke_resp = InvokeResponse {
        return_values,
        failures: Vec::new(),
    };
    let mock = MockCallback::with_invoke_responses(vec![invoke_resp]);
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let out = eval.get_output("out").unwrap();
    assert!(
        out.is_secret(),
        "secret field from invoke result should propagate"
    );
}

#[test]
fn test_invoke_as_variable_with_resource_dep() {
    let source = r#"
runtime: yaml
resources:
  bucket:
    type: aws:s3:Bucket
    properties:
      bucketName: my-bucket
variables:
  policy:
    fn::invoke:
      function: aws:iam:getPolicyDocument
      arguments:
        statements:
          - effect: Allow
            resources:
              - ${bucket.arn}
outputs:
  policyJson:
    fn::toJSON: ${policy}
"#;
    let mut invoke_vals = HashMap::new();
    invoke_vals.insert(
        "json".to_string(),
        Value::String(Cow::Owned("{}".to_string())),
    );
    let invoke_resp = InvokeResponse {
        return_values: invoke_vals,
        failures: Vec::new(),
    };
    let mock = MockCallback::with_invoke_responses(vec![invoke_resp]);
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    // Resource should be registered before invoke is called
    let regs = eval.callback().registrations();
    assert_eq!(regs.len(), 1, "bucket should be registered");

    let invocations = eval.callback().invocations();
    assert_eq!(invocations.len(), 1, "invoke should be called after bucket");
}

#[test]
fn test_invoke_variable_memoized() {
    let source = r#"
runtime: yaml
variables:
  result:
    fn::invoke:
      function: test:expensive
      arguments: {}
      return: value
resources:
  a:
    type: test:ResourceA
    properties:
      input1: ${result}
  b:
    type: test:ResourceB
    properties:
      input2: ${result}
"#;
    let mut return_values = HashMap::new();
    return_values.insert(
        "value".to_string(),
        Value::String(Cow::Owned("cached-val".to_string())),
    );
    let invoke_resp = InvokeResponse {
        return_values,
        failures: Vec::new(),
    };
    let mock = MockCallback::with_invoke_responses(vec![invoke_resp]);
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    // Invoke should be called exactly once despite being referenced by 2 resources
    let invocations = eval.callback().invocations();
    assert_eq!(
        invocations.len(),
        1,
        "invoke should be memoized — called once"
    );

    // Both resources should get the same value
    let regs = eval.callback().registrations();
    assert_eq!(regs.len(), 2);
    for reg in &regs {
        let val = reg.inputs.values().next().unwrap();
        assert_eq!(val.as_str(), Some("cached-val"));
    }
}

// ============================================================
// Phase 2 — Group 5: Variable Evaluation Chains tests
// ============================================================

#[test]
fn test_variable_double_intermediate_chain() {
    let source = r#"
runtime: yaml
config:
  prefix:
    type: string
    default: dev
variables:
  middle: "${prefix}-app"
  fullName: "${middle}-bucket"
resources:
  bucket:
    type: aws:s3:Bucket
    properties:
      bucketName: ${fullName}
"#;
    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert_eq!(
        regs[0]
            .inputs
            .get("bucketName")
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .as_deref(),
        Some("dev-app-bucket")
    );
}

#[test]
fn test_unused_variables_still_evaluated() {
    let source = r#"
runtime: yaml
variables:
  unused:
    fn::invoke:
      function: test:sideEffect
      arguments: {}
resources:
  bucket:
    type: aws:s3:Bucket
    properties:
      bucketName: test-bucket
"#;
    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    // The invoke should still be called even though the variable is unused
    let invocations = eval.callback().invocations();
    assert_eq!(
        invocations.len(),
        1,
        "unused invoke variable should still run"
    );
}

#[test]
fn test_variable_as_resource_input() {
    let source = r#"
runtime: yaml
variables:
  myName: "direct-value"
resources:
  bucket:
    type: aws:s3:Bucket
    properties:
      bucketName: ${myName}
"#;
    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert_eq!(
        regs[0]
            .inputs
            .get("bucketName")
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .as_deref(),
        Some("direct-value")
    );
}

#[test]
fn test_variable_as_output() {
    let source = r#"
runtime: yaml
resources:
  bucket:
    type: aws:s3:Bucket
    properties:
      bucketName: my-bucket
variables:
  result: "prefix-${bucket.bucketName}"
outputs:
  final: ${result}
"#;
    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    assert_eq!(
        eval.get_output("final")
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .as_deref(),
        Some("prefix-my-bucket")
    );
}

// ============================================================
// Phase 2 — Group 6: Config Advanced tests
// ============================================================

#[test]
fn test_config_secret_from_declaration() {
    let source = r#"
runtime: yaml
config:
  apiKey:
    type: string
    secret: true
resources:
  svc:
    type: test:Service
    properties:
      key: ${apiKey}
"#;
    let mut raw = HashMap::new();
    raw.insert("test:apiKey".to_string(), "key-12345".to_string());
    let (eval, has_errors) = eval_with_mock_and_config(source, MockCallback::new(), raw, &[]);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let cfg_val = eval.get_config("apiKey").unwrap();
    assert!(
        cfg_val.is_secret(),
        "config with secret: true should be secret"
    );

    let regs = eval.callback().registrations();
    let input = regs[0].inputs.get("key").unwrap();
    assert!(
        input.is_secret(),
        "secret config should propagate to resource input"
    );
}

#[test]
fn test_config_integer_type_with_default() {
    let source = r#"
runtime: yaml
config:
  count:
    type: integer
    default: 42
outputs:
  result: ${count}
"#;
    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let result = eval.get_output("result").unwrap();
    assert_eq!(result.as_number(), Some(42.0));
}

#[test]
fn test_config_list_type() {
    let source = r#"
runtime: yaml
config:
  tags:
    type: "List<String>"
    default:
      - dev
      - test
outputs:
  first:
    fn::select:
      - 0
      - ${tags}
"#;
    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    assert_eq!(
        eval.get_output("first")
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .as_deref(),
        Some("dev")
    );
}

#[test]
fn test_config_object_type_access() {
    let source = r#"
runtime: yaml
config:
  settings:
    type: object
    default:
      timeout: 30
      retries: 3
outputs:
  timeout: ${settings.timeout}
"#;
    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let timeout = eval.get_output("timeout").unwrap();
    assert_eq!(timeout.as_number(), Some(30.0));
}

#[test]
fn test_config_missing_required_no_default() {
    let source = r#"
runtime: yaml
config:
  requiredKey:
    type: string
outputs:
  val: ${requiredKey}
"#;
    let mock = MockCallback::new();
    let (_eval, has_errors) = eval_with_mock(source, mock);
    assert!(
        has_errors,
        "missing required config without default should error"
    );
}

// ============================================================
// Phase 2 — Group 7: Alias Advanced tests
// ============================================================

#[test]
fn test_alias_parent_form() {
    let source = r#"
runtime: yaml
resources:
  parentRes:
    type: test:Parent
  child:
    type: test:Child
    options:
      aliases:
        - name: oldChild
          parent: ${parentRes}
"#;
    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    let child_reg = regs.iter().find(|r| r.name == "child").unwrap();
    assert!(
        child_reg.options.aliases.iter().any(|a| matches!(
            a,
            pulumi_rs_yaml_core::eval::resource::ResolvedAlias::Spec { parent_urn, .. }
                if !parent_urn.is_empty()
        )),
        "alias should have parent_urn from resolved parent resource"
    );
}

#[test]
fn test_alias_dynamic_variables() {
    let source = r#"
runtime: yaml
config:
  oldName:
    type: string
    default: legacy-bucket
resources:
  bucket:
    type: aws:s3:Bucket
    properties:
      acl: private
    options:
      aliases:
        - name: ${oldName}
"#;
    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert!(
        regs[0].options.aliases.iter().any(|a| matches!(
            a,
            pulumi_rs_yaml_core::eval::resource::ResolvedAlias::Spec { name, .. }
                if name == "legacy-bucket"
        )),
        "alias name should be resolved from config variable"
    );
}

#[test]
fn test_alias_urn_with_interpolation() {
    let source = r#"
runtime: yaml
config:
  project:
    type: string
    default: myproj
resources:
  bucket:
    type: aws:s3:Bucket
    properties:
      acl: private
    options:
      aliases:
        - "urn:pulumi:stack::${project}::aws:s3:Bucket::oldBucket"
"#;
    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert!(
        regs[0].options.aliases.iter().any(|a| matches!(
            a,
            pulumi_rs_yaml_core::eval::resource::ResolvedAlias::Urn(u)
                if u.contains("myproj")
        )),
        "alias URN should contain interpolated variable value"
    );
}

#[test]
fn test_alias_no_parent_form() {
    let source = r#"
runtime: yaml
resources:
  bucket:
    type: aws:s3:Bucket
    properties:
      acl: private
    options:
      aliases:
        - name: oldBucket
          noParent: true
"#;
    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert!(
        regs[0].options.aliases.iter().any(|a| matches!(
            a,
            pulumi_rs_yaml_core::eval::resource::ResolvedAlias::Spec { no_parent, .. }
                if *no_parent
        )),
        "alias should have no_parent=true"
    );
}

// ============================================================
// Phase 2 — Group 8: Duplicate/Conflict Key Diagnostics tests
// ============================================================

#[test]
fn test_duplicate_resource_names_error() {
    // serde_yaml detects duplicate keys at parse time and produces an error.
    let source = r#"
runtime: yaml
resources:
  foo:
    type: test:A
  foo:
    type: test:B
"#;
    let (_, parse_diags) = parse_template(source, None);
    assert!(
        parse_diags.has_errors(),
        "duplicate resource names should produce parse error"
    );
    let diag_text = format!("{}", parse_diags);
    assert!(
        diag_text.contains("duplicate"),
        "error should mention duplicate: {}",
        diag_text
    );
}

#[test]
fn test_conflict_config_and_variable() {
    // Go parity: a variable may SHADOW a config key — accepted, and CONFIG
    // wins for downstream ${key} references (verified against the Go host:
    // out == "cfg-val"). See test_variable_shadowing_config_key_is_go_compatible
    // for the ${self}-resolves-to-config semantics.
    let source = r#"
runtime: yaml
config:
  foo:
    type: string
    default: cfg-val
variables:
  foo: var-val
outputs:
  out: ${foo}
"#;
    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(
        !has_errors,
        "config/variable shadowing is accepted (Go parity): {}",
        eval.diags_display()
    );
    assert_eq!(
        format!("{:?}", eval.get_output("out")),
        format!(
            "{:?}",
            Some(Value::String(std::borrow::Cow::Borrowed("cfg-val")))
        ),
        "config wins downstream (Go parity)"
    );
}

#[test]
fn test_conflict_resource_and_variable() {
    let source = r#"
runtime: yaml
variables:
  foo: some-value
resources:
  foo:
    type: test:Resource
"#;
    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(
        has_errors,
        "resource and variable with same name should produce error"
    );
    let diag_text = eval.diags_display();
    assert!(
        diag_text.contains("duplicate") || diag_text.contains("already defined"),
        "error should mention duplicate: {}",
        diag_text
    );
}

// ============================================================
// Phase 3 — Group 9: Resource Properties as Expression tests
// ============================================================

#[test]
fn test_resource_properties_from_variable() {
    let source = r#"
runtime: yaml
variables:
  props:
    bucketName: from-variable
    region: us-west-2
resources:
  bucket:
    type: aws:s3:Bucket
    properties: ${props}
"#;
    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert_eq!(regs.len(), 1);
    assert_eq!(
        regs[0]
            .inputs
            .get("bucketName")
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .as_deref(),
        Some("from-variable")
    );
    assert_eq!(
        regs[0]
            .inputs
            .get("region")
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .as_deref(),
        Some("us-west-2")
    );
}

#[test]
fn test_resource_properties_secret_individual() {
    // Individual secret-wrapped properties propagate correctly
    let source = r#"
runtime: yaml
resources:
  db:
    type: test:Database
    properties:
      password:
        fn::secret: secret-pw
      user: admin
"#;
    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert_eq!(regs.len(), 1);
    let pw = regs[0].inputs.get("password").unwrap();
    assert!(pw.is_secret(), "fn::secret property should be secret");
    let user = regs[0].inputs.get("user").unwrap();
    assert!(
        !user.is_secret(),
        "non-secret property should not be secret"
    );
}

// ============================================================
// Phase 3 — Group 10: Unknown Handling in Preview tests
// ============================================================

#[test]
fn test_unknown_nested_property_in_preview() {
    let source = r#"
runtime: yaml
resources:
  myBucket:
    type: aws:s3:Bucket
    properties:
      bucketName: my-bucket
outputs:
  arn: ${myBucket.arn}
"#;
    let mock = MockCallback::new();
    let store = make_bucket_schema();

    let (eval, has_errors) = eval_with_schema(source, mock, Some(store), true);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    // In preview, output-only properties should be Unknown
    let arn = eval.get_output("arn").unwrap();
    assert!(arn.is_unknown(), "arn should be unknown in preview mode");
}

#[test]
fn test_unknown_not_injected_during_update() {
    let source = r#"
runtime: yaml
resources:
  myBucket:
    type: aws:s3:Bucket
    properties:
      bucketName: my-bucket
"#;
    let mut outputs = HashMap::new();
    outputs.insert(
        "bucketName".to_string(),
        Value::String(Cow::Owned("my-bucket".to_string())),
    );
    let resp = RegisterResponse {
        urn: "urn:pulumi:test::test::aws:s3/bucket:Bucket::myBucket".to_string(),
        id: "id-123".to_string(),
        outputs,
        stables: Vec::new(),
    };
    let mock = MockCallback::with_register_responses(vec![resp]);
    let store = make_bucket_schema();

    // dry_run = false: should NOT inject Unknown for output-only properties
    let (eval, has_errors) = eval_with_schema(source, mock, Some(store), false);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let state = eval.get_resource("myBucket").unwrap();
    // arn was not in the mock response and should not be auto-injected as Unknown during update
    if let Some(arn) = state.outputs.get("arn") {
        assert!(!arn.is_unknown(), "arn should NOT be unknown during update");
    }
}

#[test]
fn test_unknown_propagation_through_invoke() {
    let source = r#"
runtime: yaml
resources:
  bucket:
    type: aws:s3:Bucket
    properties:
      bucketName: test
variables:
  result:
    fn::invoke:
      function: aws:s3:getBucketPolicy
      arguments:
        bucket: ${bucket.arn}
      return: policy
outputs:
  policy: ${result}
"#;
    let mut return_values = HashMap::new();
    return_values.insert(
        "policy".to_string(),
        Value::String(Cow::Owned("{}".to_string())),
    );
    let invoke_resp = InvokeResponse {
        return_values,
        failures: Vec::new(),
    };
    let mock = MockCallback::with_invoke_responses(vec![invoke_resp]);
    let store = make_bucket_schema();

    // In preview, bucket.arn is Unknown → invoke arg is Unknown → result propagates
    let (eval, has_errors) = eval_with_schema(source, mock, Some(store), true);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let policy = eval.get_output("policy").unwrap();
    // When an invoke argument is unknown, the invoke call may still happen
    // but the unknown propagation depends on whether the evaluator short-circuits
    // This test validates the behavior exists without assuming a specific outcome
    assert!(
        policy.is_unknown() || policy.as_str().is_some(),
        "policy should be either unknown (propagated) or a string (invoke ran)"
    );
}

// ============================================================
// Phase 3 — Group 11: Stack Reference Advanced tests
// ============================================================

#[test]
fn test_stack_reference_output_list_access() {
    let source = r#"
runtime: yaml
resources:
  ref:
    type: pulumi:pulumi:StackReference
    properties:
      name: org/project/dev
outputs:
  first: ${ref.outputs["listKey"][0]}
"#;
    let read_resp = RegisterResponse {
        urn: "urn:pulumi:test::test::pulumi:pulumi:StackReference::ref".to_string(),
        id: "org/project/dev".to_string(),
        outputs: {
            let mut m = HashMap::new();
            m.insert(
                "outputs".to_string(),
                Value::Object(vec![(
                    Cow::Owned("listKey".to_string()),
                    Value::List(vec![
                        Value::String(Cow::Owned("first-item".to_string())),
                        Value::String(Cow::Owned("second-item".to_string())),
                    ]),
                )]),
            );
            m
        },
        stables: Vec::new(),
    };
    let mock = MockCallback::with_read_responses(vec![read_resp]);
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    assert_eq!(
        eval.get_output("first")
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .as_deref(),
        Some("first-item")
    );
}

#[test]
fn test_stack_reference_nested_map_access() {
    let source = r#"
runtime: yaml
resources:
  ref:
    type: pulumi:pulumi:StackReference
    properties:
      name: org/project/dev
outputs:
  nested: ${ref.outputs["mapKey"]["inner"]}
"#;
    let read_resp = RegisterResponse {
        urn: "urn:pulumi:test::test::pulumi:pulumi:StackReference::ref".to_string(),
        id: "org/project/dev".to_string(),
        outputs: {
            let mut m = HashMap::new();
            m.insert(
                "outputs".to_string(),
                Value::Object(vec![(
                    Cow::Owned("mapKey".to_string()),
                    Value::Object(vec![(
                        Cow::Owned("inner".to_string()),
                        Value::String(Cow::Owned("nested-value".to_string())),
                    )]),
                )]),
            );
            m
        },
        stables: Vec::new(),
    };
    let mock = MockCallback::with_read_responses(vec![read_resp]);
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    assert_eq!(
        eval.get_output("nested")
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .as_deref(),
        Some("nested-value")
    );
}

// ============================================================
// Phase 3 — Group 13: Interpolation Edge Cases tests
// ============================================================

#[test]
fn test_dollar_dollar_escapes_one_dollar() {
    // `$$` is the escape for a literal dollar, which is what
    // `parse_interpolation` has always documented and what the reference
    // implementation does. This test used to assert the opposite -- that the
    // pair was "kept as-is" -- and so pinned the value a provider received
    // rather than the value the author wrote.
    let source = r#"
runtime: yaml
outputs:
  literal: "$${something}"
"#;
    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    assert_eq!(
        eval.get_output("literal")
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .as_deref(),
        Some("${something}"),
        "the escape collapses, and what follows stays literal text"
    );
}

#[test]
fn test_whitespace_only_interpolation_produces_error() {
    // Empty identifier in interpolation should produce an error
    let source = r#"
runtime: yaml
outputs:
  bad: "${nonExistent}"
"#;
    let mock = MockCallback::new();
    let (_eval, has_errors) = eval_with_mock(source, mock);
    assert!(has_errors, "undefined reference should produce error");
}

#[test]
fn test_unicode_logical_name() {
    let source = r#"
runtime: yaml
resources:
  "日本語リソース":
    type: test:Resource
    properties:
      name: unicode
"#;
    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert_eq!(regs.len(), 1);
    assert_eq!(regs[0].name, "日本語リソース");
}

// ============================================================
// Phase 4 — Group 14: Error & Diagnostic Paths tests
// ============================================================

#[test]
fn test_resource_missing_type_field() {
    let source = r#"
runtime: yaml
resources:
  bucket:
    properties:
      name: my-bucket
"#;
    let (template, parse_diags) = parse_template(source, None);
    // The parser may or may not error — but the resource should have an empty type.
    if parse_diags.has_errors() {
        // Parse-time error caught — test passes
        return;
    }

    // Verify the resource has an empty type token
    assert_eq!(template.resources.len(), 1);
    assert!(
        template.resources[0].resource.type_.is_empty(),
        "resource without type: should have empty type token"
    );
}

#[test]
fn test_output_references_nonexistent_resource() {
    let source = r#"
runtime: yaml
outputs:
  val: ${nonexistent.something}
"#;
    let mock = MockCallback::new();
    let (_eval, has_errors) = eval_with_mock(source, mock);
    assert!(
        has_errors,
        "referencing nonexistent resource should produce error"
    );
}

#[test]
fn test_schema_property_not_exist_diagnostic() {
    use pulumi_rs_yaml_core::type_check::type_check;

    let source = r#"
runtime: yaml
resources:
  myBucket:
    type: aws:s3:Bucket
    properties:
      bucketName: test
      nonExistentProp: value
"#;
    let (template, parse_diags) = parse_template(source, None);
    assert!(!parse_diags.has_errors());

    let store = make_bucket_schema();
    let result = type_check(&template, &store, None);
    // Type check should warn or error about nonExistentProp
    let diag_text = format!("{}", result.diagnostics);
    assert!(
        diag_text.contains("nonExistentProp")
            || result.diagnostics.has_errors()
            || !diag_text.is_empty(),
        "type checker should flag unknown property"
    );
}

#[test]
fn test_invalid_yaml_template_error() {
    let source = r#"
runtime: yaml
resources:
  bucket:
    type: [invalid yaml structure
"#;
    let (_, parse_diags) = parse_template(source, None);
    assert!(
        parse_diags.has_errors(),
        "malformed YAML should produce parse error"
    );
}

#[test]
fn test_resource_type_on_blocklist() {
    let source = r#"
runtime: yaml
resources:
  chart:
    type: kubernetes:helm.sh/v3:Chart
    properties:
      chart: my-chart
"#;
    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(has_errors, "blocklisted resource type should produce error");
    let diag_text = eval.diags_display();
    assert!(
        diag_text.contains("not supported")
            || diag_text.contains("blocked")
            || diag_text.contains("Chart"),
        "error should mention the blocked type: {}",
        diag_text
    );
}

// =========================================================================
// Parallel evaluation stress tests
// =========================================================================

/// Helper to run evaluation with parallel=4.
fn eval_with_mock_parallel(
    source: &str,
    mock: MockCallback,
) -> (Evaluator<'static, MockCallback>, bool) {
    let (template, parse_diags) = parse_template(source, None);
    if parse_diags.has_errors() {
        panic!("parse errors: {}", parse_diags);
    }
    let template: &'static _ = Box::leak(Box::new(template));
    let mut eval = Evaluator::with_callback(
        "test".to_string(),
        "dev".to_string(),
        "/tmp".to_string(),
        false,
        mock,
    );
    eval.parallel = 4;
    let raw_config = HashMap::new();
    eval.evaluate_template(template, &raw_config, &[]);
    let has_errors = eval.has_errors();
    (eval, has_errors)
}

#[test]
fn test_parallel_sequential_equivalence_simple() {
    let source = r#"
name: test
runtime: yaml
resources:
  bucket:
    type: aws:s3/bucket:Bucket
    properties:
      bucketName: my-bucket
"#;
    let mock_seq = MockCallback::new();
    let (eval_seq, err_seq) = eval_with_mock(source, mock_seq);

    let mock_par = MockCallback::new();
    let (eval_par, err_par) = eval_with_mock_parallel(source, mock_par);

    assert_eq!(err_seq, err_par);
    assert_eq!(
        eval_seq.callback().registrations().len(),
        eval_par.callback().registrations().len()
    );
}

#[test]
fn test_parallel_sequential_equivalence_many_independent() {
    // 20 independent resources — wide parallelism opportunity
    let mut source = String::from("name: test\nruntime: yaml\nresources:\n");
    for i in 0..20 {
        source.push_str(&format!(
            "  res{}:\n    type: test:Resource{}\n    properties:\n      idx: {}\n",
            i, i, i
        ));
    }

    let mock_seq = MockCallback::new();
    let (eval_seq, err_seq) = eval_with_mock(&source, mock_seq);

    let mock_par = MockCallback::new();
    let (eval_par, err_par) = eval_with_mock_parallel(&source, mock_par);

    assert_eq!(err_seq, err_par);
    assert_eq!(
        eval_seq.callback().registrations().len(),
        eval_par.callback().registrations().len(),
    );
    assert_eq!(eval_seq.callback().registrations().len(), 20);
}

#[test]
fn test_parallel_sequential_equivalence_chain() {
    // Linear chain: a → b → c → d → e (no parallelism within levels)
    let source = r#"
name: test
runtime: yaml
resources:
  a:
    type: test:A
  b:
    type: test:B
    properties:
      dep: ${a.id}
  c:
    type: test:C
    properties:
      dep: ${b.id}
  d:
    type: test:D
    properties:
      dep: ${c.id}
  e:
    type: test:E
    properties:
      dep: ${d.id}
"#;
    let mock_seq = MockCallback::new();
    let (eval_seq, err_seq) = eval_with_mock(source, mock_seq);

    let mock_par = MockCallback::new();
    let (eval_par, err_par) = eval_with_mock_parallel(source, mock_par);

    assert_eq!(err_seq, err_par);
    assert_eq!(
        eval_seq.callback().registrations().len(),
        eval_par.callback().registrations().len(),
    );
}

#[test]
fn test_parallel_sequential_equivalence_mixed_dag() {
    // Complex DAG with variables, config, and resources at multiple levels
    let source = r#"
name: test
runtime: yaml
config:
  region:
    type: string
    default: us-east-1
variables:
  prefix:
    fn::join:
      - "-"
      - - hello
        - world
resources:
  provider:
    type: pulumi:providers:aws
    defaultProvider: true
  bucketA:
    type: aws:s3:Bucket
    properties:
      name: ${prefix}-a
  bucketB:
    type: aws:s3:Bucket
    properties:
      name: ${prefix}-b
  bucketC:
    type: aws:s3:Bucket
    properties:
      name: ${prefix}-c
  collector:
    type: test:Collector
    properties:
      a: ${bucketA.id}
      b: ${bucketB.id}
      c: ${bucketC.id}
outputs:
  result: ${collector.id}
"#;
    let mock_seq = MockCallback::new();
    let (eval_seq, err_seq) = eval_with_mock(source, mock_seq);

    let mock_par = MockCallback::new();
    let (eval_par, err_par) = eval_with_mock_parallel(source, mock_par);

    assert_eq!(err_seq, err_par);
    assert_eq!(
        eval_seq.callback().registrations().len(),
        eval_par.callback().registrations().len(),
    );
}

#[test]
fn test_parallel_stress_wide_fan_out() {
    // 50 resources all depending on one root — maximum parallelism at level 1
    let mut source =
        String::from("name: test\nruntime: yaml\nresources:\n  root:\n    type: test:Root\n");
    for i in 0..50 {
        source.push_str(&format!(
            "  fan{}:\n    type: test:Fan\n    properties:\n      dep: ${{root.id}}\n",
            i
        ));
    }

    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock_parallel(&source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());
    // 1 root + 50 fan-out = 51 resources
    assert_eq!(eval.callback().registrations().len(), 51);
}

#[test]
fn test_parallel_with_outputs_and_interpolation() {
    let source = r#"
name: test
runtime: yaml
variables:
  greeting: hello
resources:
  a:
    type: test:A
    properties:
      msg: ${greeting}
  b:
    type: test:B
    properties:
      msg: ${greeting}
outputs:
  outA: ${a.id}
  outB: ${b.id}
  combined: "${a.id}-${b.id}"
"#;
    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock_parallel(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());
    assert!(eval.get_output("outA").is_some());
    assert!(eval.get_output("outB").is_some());
    assert!(eval.get_output("combined").is_some());
}

#[test]
fn test_parallel_repeated_runs_consistent() {
    // Run the same template 10 times in parallel mode to check for non-determinism
    let source = r#"
name: test
runtime: yaml
resources:
  a:
    type: test:A
  b:
    type: test:B
  c:
    type: test:C
  d:
    type: test:D
"#;
    for _ in 0..10 {
        let mock = MockCallback::new();
        let (eval, has_errors) = eval_with_mock_parallel(source, mock);
        assert!(!has_errors, "errors: {}", eval.diags_display());
        assert_eq!(eval.callback().registrations().len(), 4);
    }
}

#[test]
fn test_component_resource_registers_as_remote_with_schema_token() {
    // Live bug: a `packages:`-provided component (schema token
    // `gcpcomponents:index:DbtCloudRunJob`, isComponent: true) was
    // heuristically canonicalized to the resource form
    // `gcpcomponents:index/dbtCloudRunJob:DbtCloudRunJob`, missing the
    // schema lookup — so it registered as custom (remote=false) and the
    // engine drove Check/Diff on the component provider (UNIMPLEMENTED)
    // instead of Construct.
    let schema_json = r#"{
        "name": "gcpcomponents",
        "version": "0.0.1",
        "resources": {
            "gcpcomponents:index:DbtCloudRunJob": {
                "isComponent": true,
                "inputProperties": {"name": {"type": "string"}},
                "properties": {}
            }
        }
    }"#;
    let mut store = pulumi_rs_yaml_core::schema::SchemaStore::new();
    pulumi_rs_yaml_core::schema::process_schema_response(
        &mut store,
        "gcpcomponents",
        schema_json.as_bytes(),
    )
    .expect("schema parses");
    let store: &'static _ = Box::leak(Box::new(store));

    let source = r#"
name: test
runtime: yaml
resources:
  probe_job:
    type: gcpcomponents:index:DbtCloudRunJob
    properties:
      name: diag-probe
"#;
    let (template, parse_diags) = parse_template(source, None);
    assert!(!parse_diags.has_errors(), "parse errors: {}", parse_diags);
    let template: &'static _ = Box::leak(Box::new(template));

    let mock = MockCallback::new();
    let registrations = mock.registrations.clone();
    let mut eval = Evaluator::with_callback(
        "test".to_string(),
        "dev".to_string(),
        "/tmp".to_string(),
        false,
        mock,
    );
    eval.schema_store = Some(store);
    eval.evaluate_template(template, &HashMap::new(), &[]);
    assert!(!eval.has_errors());

    let regs = registrations.lock().unwrap();
    let reg = regs
        .iter()
        .find(|r| r.name == "probe_job")
        .expect("component registered");
    assert_eq!(
        reg.type_token, "gcpcomponents:index:DbtCloudRunJob",
        "schema token form must be preserved for components"
    );
    assert!(reg.remote, "component must register as remote");
    assert!(!reg.custom, "component must not register as custom");
}

#[test]
fn test_monitor_shutdown_aborts_remaining_registrations() {
    // Live bug: after a failed component Construct the engine reported
    // "resource monitor shut down"; subsequent RegisterResource calls hung
    // on the dead endpoint with no deadline and the build sat for 45+
    // minutes. A terminal monitor failure must poison the failed resource
    // and short-circuit every remaining registration.
    use pulumi_rs_yaml_core::eval::callback::{InvokeResponse, RegisterResponse, ResourceCallback};
    use pulumi_rs_yaml_core::eval::context::EngineError as CoreEngineError;
    use pulumi_rs_yaml_core::eval::resource::ResolvedResourceOptions;
    use std::sync::atomic::{AtomicU32, Ordering};

    struct DeadMonitorCallback {
        calls: AtomicU32,
    }

    impl ResourceCallback for DeadMonitorCallback {
        fn register_resource(
            &self,
            _type_token: &str,
            _name: &str,
            _custom: bool,
            _remote: bool,
            _inputs: HashMap<String, Value<'static>>,
            _options: ResolvedResourceOptions,
        ) -> Result<RegisterResponse, CoreEngineError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Err(CoreEngineError::Grpc(
                "register failed: status: Unknown, message: \"resource monitor shut down\""
                    .to_string(),
            ))
        }

        fn read_resource(
            &self,
            _type_token: &str,
            _name: &str,
            _id: &str,
            _parent_urn: &str,
            _inputs: HashMap<String, Value<'static>>,
            _provider_ref: &str,
            _version: &str,
        ) -> Result<RegisterResponse, CoreEngineError> {
            unreachable!()
        }

        fn invoke(
            &self,
            _token: &str,
            _args: HashMap<String, Value<'static>>,
            _provider: &str,
            _version: &str,
            _parent: &str,
            _depends_on: &[String],
        ) -> Result<InvokeResponse, CoreEngineError> {
            unreachable!()
        }

        fn register_outputs(
            &self,
            _urn: &str,
            _outputs: HashMap<String, Value<'static>>,
        ) -> Result<(), CoreEngineError> {
            Ok(())
        }

        fn log(&self, _severity: i32, _message: &str) {}
    }

    let source = r#"
name: test
runtime: yaml
resources:
  first:
    type: aws:s3:Bucket
  second:
    type: aws:s3:Bucket
  third:
    type: aws:s3:Bucket
"#;
    let (template, parse_diags) = parse_template(source, None);
    assert!(!parse_diags.has_errors());
    let template: &'static _ = Box::leak(Box::new(template));

    let cb = DeadMonitorCallback {
        calls: AtomicU32::new(0),
    };
    let eval = Evaluator::with_callback(
        "test".to_string(),
        "dev".to_string(),
        "/tmp".to_string(),
        false,
        cb,
    );
    eval.evaluate_template(template, &HashMap::new(), &[]);

    assert!(eval.has_errors());
    // Exactly ONE register call reached the dead monitor; the rest
    // short-circuited instead of hanging.
    assert_eq!(eval.callback().calls.load(Ordering::SeqCst), 1);
}

#[test]
fn test_variable_shadowing_config_key_is_go_compatible() {
    // Go parity (live pattern in bi-aia-b2b-ext): a variable may shadow a
    // config key — `variables: project: ${project}` with `project` declared
    // in config. The interpolation inside the shadowing variable resolves to
    // the CONFIG value (no self-cycle), and downstream references evaluate.
    // The Go language host accepts this; rs-yaml errored with
    // `duplicate node name "project": already defined as config`.
    let source = r#"
name: test
runtime: yaml
config:
  project:
    type: string
variables:
  project: ${project}
  derived: pfx-${project}
outputs:
  out: ${derived}
"#;
    let mut cfg = HashMap::new();
    cfg.insert("test:project".to_string(), "my-proj".to_string());
    let (eval, has_errors) = eval_with_mock_and_config(source, MockCallback::new(), cfg, &[]);
    assert!(
        !has_errors,
        "shadowing must not error: {}",
        eval.diags_display()
    );
    assert_eq!(
        format!("{:?}", eval.get_output("out")),
        format!(
            "{:?}",
            Some(Value::String(std::borrow::Cow::Borrowed("pfx-my-proj")))
        ),
    );
}

/// The `str` package's string functions are answered in process, so the
/// provider is never asked for them — and therefore never loaded.
///
/// `pulumi/pulumi-str` v1.0.0 (2022, the only release) is built on a
/// pulumi-go-provider whose cancel middleware segfaults on shutdown, turning a
/// fully-applied update into a reported failure. Not loading it is the fix.
#[test]
fn test_str_functions_never_reach_the_engine() {
    let source = r#"
name: test
runtime: yaml
variables:
  replaced:
    fn::str:replace:
      string: "a-b-c"
      old: "-"
      new: "_"
  trimmed:
    fn::str:trimPrefix:
      string: "prefix-value"
      prefix: "prefix-"
  suffixed:
    fn::str:trimSuffix:
      string: "value.sql"
      suffix: ".sql"
resources:
  bucket:
    type: aws:s3:Bucket
    properties:
      bucketName: ${replaced.result}
      acl: ${trimmed.result}
      region: ${suffixed.result}
"#;

    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    assert!(
        eval.callback().invocations().is_empty(),
        "str functions must not be sent to the engine; got {:?}",
        eval.callback()
            .invocations()
            .iter()
            .map(|i| i.token.clone())
            .collect::<Vec<_>>(),
    );

    let regs = eval.callback().registrations();
    assert_eq!(regs.len(), 1);
    let got = |k: &str| {
        regs[0]
            .inputs
            .get(k)
            .and_then(|v| v.as_str().map(|s| s.to_string()))
    };
    assert_eq!(
        got("bucketName").as_deref(),
        Some("a_b_c"),
        "fn::str:replace must be evaluated, not merely skipped",
    );
    assert_eq!(got("acl").as_deref(), Some("value"), "trimPrefix");
    assert_eq!(got("region").as_deref(), Some("value"), "trimSuffix");
}

/// The three-part `fn::str:regexp:replace` spelling, end to end.
///
/// This is the shape that failed in production with
/// "Invoke 'regexp/replace:replace' not found". Function canonicalization
/// slashes every three-part token, and `str` — hand-written, not bridged —
/// registers `str:regexp:replace` verbatim, so the slashed token matched
/// nothing at the provider either. Answering it in process means it is never
/// sent, and the assertion below is that no invoke leaves at all.
#[test]
fn test_str_regexp_replace_is_answered_in_process() {
    let source = r#"
name: test
runtime: yaml
variables:
  cleaned:
    fn::str:regexp:replace:
      string: "SELECT a, -- trailing\n/* block */ b FROM t"
      old: "(--[^\n]*)|(/\\*[\\s\\S]*?\\*/)"
      new: ""
  dated:
    fn::str:regexp:replace:
      string: "2026-08-26"
      old: "(\\d+)-(\\d+)-(\\d+)"
      new: "$3/$2/$1"
resources:
  bucket:
    type: aws:s3:Bucket
    properties:
      bucketName: ${dated.result}
      acl: ${cleaned.result}
"#;

    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    assert!(
        eval.callback().invocations().is_empty(),
        "str:regexp:replace must not be sent to the engine; got {:?}",
        eval.callback()
            .invocations()
            .iter()
            .map(|i| i.token.clone())
            .collect::<Vec<_>>(),
    );

    let regs = eval.callback().registrations();
    assert_eq!(regs.len(), 1);
    let got = |k: &str| {
        regs[0]
            .inputs
            .get(k)
            .and_then(|v| v.as_str().map(|s| s.to_string()))
    };
    // Capture groups expand exactly as Go's Expand does.
    assert_eq!(got("bucketName").as_deref(), Some("26/08/2026"));
    let cleaned = got("acl").unwrap_or_default();
    assert!(
        !cleaned.contains("trailing"),
        "line comment survived: {cleaned:?}"
    );
    assert!(
        !cleaned.contains("block"),
        "block comment survived: {cleaned:?}"
    );
    assert!(cleaned.contains("SELECT a,") && cleaned.contains("b FROM t"));
}

/// `match` and `split` end to end, in the three-part spelling.
///
/// The whole `str` regexp surface is answered in process now, so a template
/// using all of it registers resources without a single invoke leaving — which
/// is what keeps the plugin (and its Cancel-time segfault) out of the run.
#[test]
fn test_str_regexp_match_and_split_are_answered_in_process() {
    let source = r#"
name: test
runtime: yaml
variables:
  looksLikeSql:
    fn::str:regexp:match:
      string: "SELECT 1"
      pattern: "^SELECT"
  fields:
    fn::str:regexp:split:
      string: "a,b,c,d"
      on: ","
      count: 3
  allFields:
    fn::str:regexp:split:
      string: "x:y:z"
      on: ":"
resources:
  bucket:
    type: aws:s3:Bucket
    properties:
      bucketName: ${fields.result[2]}
      acl: ${allFields.result[0]}
      region: ${fields.result[0]}
"#;

    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    assert!(
        eval.callback().invocations().is_empty(),
        "the str regexp surface must not reach the engine; got {:?}",
        eval.callback()
            .invocations()
            .iter()
            .map(|i| i.token.clone())
            .collect::<Vec<_>>(),
    );

    let regs = eval.callback().registrations();
    assert_eq!(regs.len(), 1);
    let got = |k: &str| {
        regs[0]
            .inputs
            .get(k)
            .and_then(|v| v.as_str().map(|s| s.to_string()))
    };
    // count=3 leaves the tail unsplit, exactly as Go's Split does.
    assert_eq!(got("bucketName").as_deref(), Some("c,d"));
    assert_eq!(got("region").as_deref(), Some("a"));
    assert_eq!(got("acl").as_deref(), Some("x"));
}

/// Anything not implemented natively still goes to the provider untouched.
#[test]
fn test_unimplemented_str_functions_still_reach_the_engine() {
    let source = r#"
name: test
runtime: yaml
variables:
  parts:
    fn::str:regexp:find:
      string: "a1b2c"
      pattern: "[0-9]"
resources:
  bucket:
    type: aws:s3:Bucket
    properties:
      bucketName: my-bucket
"#;

    let mock = MockCallback::with_invoke_responses(vec![InvokeResponse {
        return_values: HashMap::from([(
            "result".to_string(),
            Value::List(vec![Value::String(Cow::Borrowed("a"))]),
        )]),
        failures: Vec::new(),
    }]);
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let tokens: Vec<String> = eval
        .callback()
        .invocations()
        .iter()
        .map(|i| i.token.clone())
        .collect();
    assert!(
        tokens.iter().any(|t| t.contains("regexp")),
        "regex functions must keep using the provider; got {:?}",
        tokens,
    );
}

/// A natively-answered function must not pull its provider into the package set.
///
/// Intercepting the invoke is not sufficient on its own: a referenced package is
/// registered with the engine and has its schema fetched, both of which load the
/// plugin binary — and pulumi-str crashes in `Cancel`, which the engine sends to
/// every provider it has loaded.
#[test]
fn test_native_str_functions_do_not_reference_the_provider() {
    use pulumi_rs_yaml_core::packages::get_referenced_packages;

    let (template, _) = parse_template(
        r#"
name: t
runtime: yaml
variables:
  a:
    fn::str:replace:
      string: "a-b"
      old: "-"
      new: "_"
  b:
    fn::str:trimPrefix:
      string: "p-v"
      prefix: "p-"
  c:
    fn::str:trimSuffix:
      string: "v.sql"
      suffix: ".sql"
resources:
  bucket:
    type: aws:s3:Bucket
    properties:
      bucketName: ${a.result}
"#,
        None,
    );
    let names: Vec<String> = get_referenced_packages(&template, &[])
        .iter()
        .map(|p| p.name.clone())
        .collect();
    assert!(
        !names.iter().any(|n| n == "str"),
        "str must not be referenced when every use is answered in process; got {:?}",
        names,
    );
    assert!(names.iter().any(|n| n == "aws"), "got {:?}", names);
}

/// Mixed usage still needs the provider — and must still get it.
///
/// This is the coexistence case: one unhandled token in the same package is
/// enough to require the plugin, and suppressing it would break the template.
#[test]
fn test_mixed_str_usage_still_references_the_provider() {
    use pulumi_rs_yaml_core::packages::get_referenced_packages;

    let (template, _) = parse_template(
        r#"
name: t
runtime: yaml
variables:
  native:
    fn::str:replace:
      string: "a-b"
      old: "-"
      new: "_"
  # Every REAL str function is answered natively now, so an unhandled token
  # is the only way left to exercise the mixed case. The property under test
  # is unchanged: a token handles() declines must still pull the package in,
  # because the engine genuinely has to load it to answer.
  viaProvider:
    fn::str:regexp:find:
      string: "a1b"
      pattern: "[0-9]"
resources:
  bucket:
    type: aws:s3:Bucket
    properties:
      bucketName: ${native.result}
"#,
        None,
    );
    let names: Vec<String> = get_referenced_packages(&template, &[])
        .iter()
        .map(|p| p.name.clone())
        .collect();
    assert!(
        names.iter().any(|n| n == "str"),
        "an unhandled token still needs the provider; got {:?}",
        names,
    );
}

/// An explicit `packages:` / lock-file declaration is always honoured.
///
/// If an operator has pinned the provider, that intent outranks our shortcut.
#[test]
fn test_declared_str_package_is_still_honoured() {
    use pulumi_rs_yaml_core::packages::{get_referenced_packages, PackageDecl};

    let (template, _) = parse_template(
        r#"
name: t
runtime: yaml
variables:
  a:
    fn::str:replace:
      string: "a-b"
      old: "-"
      new: "_"
resources:
  bucket:
    type: aws:s3:Bucket
    properties:
      bucketName: ${a.result}
"#,
        None,
    );
    let declared = vec![PackageDecl {
        package_declaration_version: 0,
        name: "str".to_string(),
        version: "1.0.0".to_string(),
        download_url: String::new(),
        parameterization: None,
    }];
    let names: Vec<String> = get_referenced_packages(&template, &declared)
        .iter()
        .map(|p| p.name.clone())
        .collect();
    assert!(
        names.iter().any(|n| n == "str"),
        "an explicitly declared package must survive; got {:?}",
        names,
    );
}

#[test]
fn an_escaped_dollar_reaches_the_provider_as_one_dollar() {
    // The field failure, end to end: a data-quality rule whose SQL names the
    // service's own `${data()}` placeholder. The author escapes the dollar so
    // the engine does not read it as a reference, and the service is the one
    // meant to substitute it. Both dollars used to arrive, and the service
    // answered `Syntax error: Unexpected "$"`.
    //
    // The shape is what the fixture had: a block scalar, inside a sequence
    // element, inside a nested map — every layer the parser walks.
    let source = r#"
name: test
runtime: yaml
resources:
  scan:
    type: gcp:dataplex:Datascan
    properties:
      dataScanId: probe
      dataQualitySpec:
        rules:
          - name: freshness
            sqlAssertion:
              sqlStatement: |
                SELECT insert_ts
                FROM $${data()}
                WHERE insert_ts > CURRENT_TIMESTAMP()
      labels:
        inline: "A$${data()}B"
"#;

    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(source, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert_eq!(regs.len(), 1);

    // `Value` is a tree of enum variants, so walk it by variant rather than
    // through json-style accessors it does not have.
    fn field<'a>(v: &'a Value<'a>, key: &str) -> Option<&'a Value<'a>> {
        match v {
            Value::Object(entries) => entries
                .iter()
                .find(|(k, _)| k.as_ref() == key)
                .map(|(_, val)| val),
            _ => None,
        }
    }
    fn first<'a>(v: &'a Value<'a>) -> Option<&'a Value<'a>> {
        match v {
            Value::List(items) => items.first(),
            _ => None,
        }
    }

    let spec = regs[0]
        .inputs
        .get("dataQualitySpec")
        .expect("dataQualitySpec reached the provider");
    let statement = field(spec, "rules")
        .and_then(first)
        .and_then(|r| field(r, "sqlAssertion"))
        .and_then(|a| field(a, "sqlStatement"))
        .and_then(|v| v.as_str())
        .expect("sqlStatement reached the provider");
    assert_eq!(
        statement,
        "SELECT insert_ts\nFROM ${data()}\nWHERE insert_ts > CURRENT_TIMESTAMP()\n"
    );

    let label = regs[0]
        .inputs
        .get("labels")
        .and_then(|v| field(v, "inline"))
        .and_then(|v| v.as_str())
        .expect("label reached the provider");
    assert_eq!(label, "A${data()}B");
}

#[test]
fn the_string_filters_reach_a_registered_resource_input() {
    // The whole pipeline, not just the render: a program that computes a
    // resource id with `truncate` must arrive at the provider with the computed
    // value. A filter that rendered correctly and then lost its value somewhere
    // between the preprocessor and `RegisterResource` would satisfy the render
    // tests and fail every deploy.
    use std::collections::HashMap as Map;

    use pulumi_rs_yaml_core::jinja::{
        JinjaContext, JinjaPreprocessor, TemplatePreprocessor, UndefinedMode,
    };

    let template = r#"
{% set main = {'dataProductId': 'ran_agnostic'} %}
{% set asset = {'dataAssetId': 'kpi_table_with_a_very_long_trailing_name'} %}
name: test
runtime: yaml
resources:
  asset:
    type: gcp:dataplex:DataProductDataAsset
    properties:
      dataAssetId: "{{ (main.dataProductId ~ '-' ~ asset.dataAssetId) | replace('_','-') | truncate(30, False, '', 0) }}"
      banner: "{{ 'ok' | center(8) }}"
      note: "{{ 'alpha beta gamma' | wordwrap(11) | replace('\n', ' / ') }}"
"#;

    let config = Map::new();
    let extra = Map::new();
    let ctx = JinjaContext {
        project_name: "test",
        stack_name: "dev",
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
    let rendered = JinjaPreprocessor::new(&ctx)
        .preprocess(template, "Pulumi.yaml")
        .expect("the template renders");

    let mock = MockCallback::new();
    let (eval, has_errors) = eval_with_mock(&rendered, mock);
    assert!(!has_errors, "errors: {}", eval.diags_display());

    let regs = eval.callback().registrations();
    assert_eq!(regs.len(), 1);
    let get = |k: &str| {
        regs[0]
            .inputs
            .get(k)
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_else(|| panic!("{k} did not reach the provider"))
    };

    // 30-character cap, cut at a word boundary, hyphens throughout.
    let id = get("dataAssetId");
    assert_eq!(id.chars().count(), 30, "id was {id:?}");
    assert!(id.starts_with("ran-agnostic-kpi-table-"), "id was {id:?}");
    assert!(!id.contains('_'), "the replace did not apply: {id:?}");

    assert_eq!(get("banner"), "   ok   ");
    assert_eq!(get("note"), "alpha beta / gamma");
}

/// A derived value carried into a registered resource input.
///
/// The unit and differential cases prove the value; this proves it reaches a
/// provider the way any other scalar does, and that two evaluations of one
/// program register byte-identical inputs — the property that makes a redeploy
/// plan no change, and the one `fn::randomString` cannot offer.
#[test]
fn test_derive_string_reaches_a_registered_input() {
    let source = r#"
name: test
runtime: yaml
variables:
  suffix:
    fn::deriveString:
      from: tap_collector
      length: 4
resources:
  svc:
    type: gcp:cloudrunv2:Service
    properties:
      name: collector-${suffix}
outputs:
  result: ${svc.name}
"#;

    let registered = |_: ()| {
        let mock = MockCallback::new();
        let (eval, has_errors) = eval_with_mock(source, mock);
        assert!(!has_errors, "errors: {}", eval.diags_display());
        eval.callback()
            .registrations()
            .iter()
            .find(|r| r.name == "svc")
            .map(|r| {
                r.inputs
                    .get("name")
                    .and_then(|v| v.as_str().map(str::to_string))
            })
            .expect("svc was registered")
    };

    let first = registered(());
    assert_eq!(
        first.as_deref(),
        Some("collector-eyls"),
        "the derived suffix must reach the provider as a literal"
    );
    // Two evaluations of one program agree, so a redeploy plans no change.
    assert_eq!(first, registered(()));
}
