// Author: spicyzhug@gmail.com
// Copyright: lituus-io, all rights reserved

//! Component provider: a gRPC ResourceProvider that handles Construct
//! calls for YAML-defined component resources.
//!
//! When a YAML template declares `components:`, the language host spawns
//! this provider via `RunPlugin`. The Pulumi engine then calls `Construct`
//! on this provider for each component instantiation.

use std::collections::HashMap;

use tonic::{Request, Response, Status};

use pulumi_rs_yaml_core::ast::template::TemplateDecl;
use pulumi_rs_yaml_core::eval::callback::ResourceCallback;
use pulumi_rs_yaml_core::eval::evaluator::Evaluator;
use pulumi_rs_yaml_core::eval::protobuf::protobuf_to_value;
use pulumi_rs_yaml_core::eval::resource::ResolvedResourceOptions;
use pulumi_rs_yaml_core::eval::value::Value;
use pulumi_rs_yaml_proto::pulumirpc;

use crate::clients::GrpcCallback;

/// A gRPC ResourceProvider that handles component construction.
pub struct ComponentProvider {
    /// The engine address for creating inner gRPC callbacks.
    pub engine_address: String,
    /// The monitor address for creating inner gRPC callbacks.
    pub monitor_address: String,
    /// The template containing component declarations (leaked to 'static).
    pub template: &'static TemplateDecl<'static>,
    /// The JSON-encoded schema for this package.
    pub schema_json: String,
    /// Project name for evaluator context.
    pub project: String,
    /// Stack name for evaluator context.
    pub stack: String,
    /// Whether we're in preview mode.
    pub dry_run: bool,
}

/// What one `Construct` call runs with.
#[derive(Debug, PartialEq, Eq)]
struct ConstructSettings {
    monitor_address: String,
    project: String,
    stack: String,
    dry_run: bool,
}

impl ComponentProvider {
    /// The engine says, on every `Construct`, which monitor to register
    /// with, which project and stack this is, and whether it is a preview.
    /// The request is believed over what the provider was started with,
    /// which is the fallback for a field the engine left empty. A preview
    /// evaluated as an update is how a component's inner resources come to
    /// act on values that are not known yet.
    fn construct_settings(&self, req: &pulumirpc::ConstructRequest) -> ConstructSettings {
        let pick = |from_request: &str, fallback: &str| {
            if from_request.is_empty() {
                fallback.to_string()
            } else {
                from_request.to_string()
            }
        };
        ConstructSettings {
            monitor_address: pick(&req.monitor_endpoint, &self.monitor_address),
            project: pick(&req.project, &self.project),
            stack: pick(&req.stack, &self.stack),
            dry_run: req.dry_run || self.dry_run,
        }
    }
}

#[tonic::async_trait]
impl pulumirpc::resource_provider_server::ResourceProvider for ComponentProvider {
    async fn handshake(
        &self,
        _request: Request<pulumirpc::ProviderHandshakeRequest>,
    ) -> Result<Response<pulumirpc::ProviderHandshakeResponse>, Status> {
        Ok(Response::new(pulumirpc::ProviderHandshakeResponse {
            ..Default::default()
        }))
    }

    async fn parameterize(
        &self,
        _request: Request<pulumirpc::ParameterizeRequest>,
    ) -> Result<Response<pulumirpc::ParameterizeResponse>, Status> {
        Err(Status::unimplemented("Parameterize"))
    }

    async fn get_schema(
        &self,
        _request: Request<pulumirpc::GetSchemaRequest>,
    ) -> Result<Response<pulumirpc::GetSchemaResponse>, Status> {
        Ok(Response::new(pulumirpc::GetSchemaResponse {
            schema: self.schema_json.clone(),
        }))
    }

    async fn configure(
        &self,
        _request: Request<pulumirpc::ConfigureRequest>,
    ) -> Result<Response<pulumirpc::ConfigureResponse>, Status> {
        Ok(Response::new(pulumirpc::ConfigureResponse {
            accept_secrets: true,
            supports_preview: true,
            accept_resources: true,
            accept_outputs: true,
            supports_autonaming_configuration: false,
        }))
    }

    async fn construct(
        &self,
        request: Request<pulumirpc::ConstructRequest>,
    ) -> Result<Response<pulumirpc::ConstructResponse>, Status> {
        let req = request.into_inner();

        // Parse component type: "pkg:index:ComponentName" → extract "ComponentName"
        let component_name = req
            .r#type
            .rsplit(':')
            .next()
            .ok_or_else(|| Status::invalid_argument("invalid component type"))?;

        // Find the matching component declaration
        let component = self
            .template
            .components
            .iter()
            .find(|c| c.key.as_ref() == component_name)
            .ok_or_else(|| {
                Status::not_found(format!(
                    "component '{}' not found in template",
                    component_name
                ))
            })?;

        // Connect gRPC clients for inner resource registration
        let settings = self.construct_settings(&req);
        let callback = GrpcCallback::connect(&settings.monitor_address, &self.engine_address)
            .await
            .map_err(|e| Status::internal(format!("failed to connect: {}", e)))?;

        // Register the component resource itself (custom=false, remote=false)
        let comp_resp = callback
            .register_resource(
                &req.r#type,
                &req.name,
                false,
                false,
                HashMap::new(),
                ResolvedResourceOptions {
                    // The component sits under the parent the engine names.
                    parent_urn: (!req.parent.is_empty()).then(|| req.parent.clone()),
                    ..Default::default()
                },
            )
            .map_err(|e| Status::internal(format!("failed to register component: {}", e)))?;

        let component_urn = comp_resp.urn.clone();

        // Build a synthetic TemplateDecl from the component's body
        let synthetic = TemplateDecl {
            meta: pulumi_rs_yaml_core::syntax::ExprMeta::no_span(),
            name: self.template.name.clone(),
            namespace: self.template.namespace.clone(),
            description: None,
            pulumi: Default::default(),
            config: component.component.inputs.clone(),
            variables: component.component.variables.clone(),
            resources: component.component.resources.clone(),
            outputs: component.component.outputs.clone(),
            components: Vec::new(),
            starlark_functions: Vec::new(),
        };

        // Leak the synthetic template so it has 'static lifetime
        let synthetic: &'static _ = Box::leak(Box::new(synthetic));

        // Create evaluator for the component body
        let mut eval = Evaluator::with_callback(
            settings.project,
            settings.stack,
            std::env::current_dir()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string(),
            settings.dry_run,
            callback,
        );

        // Set component parent so inner resources inherit this component as parent
        eval.component_parent_urn = Some(component_urn.clone());

        // Convert construct inputs to raw config strings for the evaluator
        let raw_config = convert_construct_inputs(&req);

        // Evaluate the component body
        eval.evaluate_template(synthetic, &raw_config, &[]);

        if eval.has_errors() {
            let errors = eval.diag_errors();
            return Err(Status::internal(format!(
                "component evaluation failed: {}",
                errors.join("; ")
            )));
        }

        // Collect outputs
        let output_values: HashMap<String, Value<'static>> = eval
            .take_outputs()
            .into_iter()
            .map(|(k, v)| (k, v.into_owned()))
            .collect();

        // Register outputs on the component
        eval.callback()
            .register_outputs(&component_urn, output_values.clone())
            .map_err(|e| {
                Status::internal(format!("failed to register component outputs: {}", e))
            })?;

        // Convert outputs to protobuf
        let state_fields: std::collections::BTreeMap<String, prost_types::Value> = output_values
            .iter()
            .map(|(k, v)| {
                (
                    k.clone(),
                    pulumi_rs_yaml_core::eval::protobuf::value_to_protobuf(v),
                )
            })
            .collect();

        Ok(Response::new(pulumirpc::ConstructResponse {
            urn: component_urn,
            state: Some(prost_types::Struct {
                fields: state_fields,
            }),
            state_dependencies: HashMap::new(),
        }))
    }

    // --- Stub implementations for unused RPCs ---

    async fn check_config(
        &self,
        _request: Request<pulumirpc::CheckRequest>,
    ) -> Result<Response<pulumirpc::CheckResponse>, Status> {
        Err(Status::unimplemented("CheckConfig"))
    }

    async fn diff_config(
        &self,
        _request: Request<pulumirpc::DiffRequest>,
    ) -> Result<Response<pulumirpc::DiffResponse>, Status> {
        Err(Status::unimplemented("DiffConfig"))
    }

    async fn invoke(
        &self,
        _request: Request<pulumirpc::InvokeRequest>,
    ) -> Result<Response<pulumirpc::InvokeResponse>, Status> {
        Err(Status::unimplemented("Invoke"))
    }

    async fn call(
        &self,
        _request: Request<pulumirpc::CallRequest>,
    ) -> Result<Response<pulumirpc::CallResponse>, Status> {
        Err(Status::unimplemented("Call"))
    }

    async fn check(
        &self,
        _request: Request<pulumirpc::CheckRequest>,
    ) -> Result<Response<pulumirpc::CheckResponse>, Status> {
        Err(Status::unimplemented("Check"))
    }

    async fn diff(
        &self,
        _request: Request<pulumirpc::DiffRequest>,
    ) -> Result<Response<pulumirpc::DiffResponse>, Status> {
        Err(Status::unimplemented("Diff"))
    }

    async fn create(
        &self,
        _request: Request<pulumirpc::CreateRequest>,
    ) -> Result<Response<pulumirpc::CreateResponse>, Status> {
        Err(Status::unimplemented("Create"))
    }

    async fn read(
        &self,
        _request: Request<pulumirpc::ReadRequest>,
    ) -> Result<Response<pulumirpc::ReadResponse>, Status> {
        Err(Status::unimplemented("Read"))
    }

    async fn update(
        &self,
        _request: Request<pulumirpc::UpdateRequest>,
    ) -> Result<Response<pulumirpc::UpdateResponse>, Status> {
        Err(Status::unimplemented("Update"))
    }

    async fn delete(
        &self,
        _request: Request<pulumirpc::DeleteRequest>,
    ) -> Result<Response<()>, Status> {
        Err(Status::unimplemented("Delete"))
    }

    async fn cancel(&self, _request: Request<()>) -> Result<Response<()>, Status> {
        Ok(Response::new(()))
    }

    async fn get_plugin_info(
        &self,
        _request: Request<()>,
    ) -> Result<Response<pulumirpc::PluginInfo>, Status> {
        Ok(Response::new(pulumirpc::PluginInfo {
            version: "0.0.1".to_string(),
        }))
    }

    async fn attach(
        &self,
        _request: Request<pulumirpc::PluginAttach>,
    ) -> Result<Response<()>, Status> {
        Ok(Response::new(()))
    }

    async fn get_mapping(
        &self,
        _request: Request<pulumirpc::GetMappingRequest>,
    ) -> Result<Response<pulumirpc::GetMappingResponse>, Status> {
        Ok(Response::new(pulumirpc::GetMappingResponse {
            provider: String::new(),
            data: Vec::new(),
        }))
    }

    async fn get_mappings(
        &self,
        _request: Request<pulumirpc::GetMappingsRequest>,
    ) -> Result<Response<pulumirpc::GetMappingsResponse>, Status> {
        Ok(Response::new(pulumirpc::GetMappingsResponse {
            providers: Vec::new(),
        }))
    }
}

/// Converts ConstructRequest inputs to raw config strings for the evaluator.
fn convert_construct_inputs(req: &pulumirpc::ConstructRequest) -> HashMap<String, String> {
    let mut config = HashMap::new();
    if let Some(ref inputs) = req.inputs {
        for (k, v) in &inputs.fields {
            let eval_val = protobuf_to_value(v.clone());
            match &eval_val {
                Value::String(s) => {
                    config.insert(k.clone(), s.to_string());
                }
                Value::Number(n) => {
                    config.insert(k.clone(), n.to_string());
                }
                Value::Bool(b) => {
                    config.insert(k.clone(), b.to_string());
                }
                _ => {
                    let json = eval_val.to_json();
                    config.insert(k.clone(), json.to_string());
                }
            }
        }
    }
    config
}

#[cfg(test)]
mod tests {
    use super::*;

    fn provider() -> ComponentProvider {
        let template: &'static TemplateDecl<'static> = Box::leak(Box::new(
            pulumi_rs_yaml_core::ast::parse::parse_template("name: t\nruntime: yaml\n", None).0,
        ));
        ComponentProvider {
            engine_address: "127.0.0.1:1".to_string(),
            monitor_address: "127.0.0.1:2".to_string(),
            template,
            schema_json: String::new(),
            project: String::new(),
            stack: String::new(),
            dry_run: false,
        }
    }

    /// A preview was evaluated as an update: the provider ran every
    /// `Construct` with the `dry_run: false` it was started with.
    #[test]
    fn construct_runs_with_what_the_request_says() {
        let req = pulumirpc::ConstructRequest {
            project: "proj".to_string(),
            stack: "dev".to_string(),
            dry_run: true,
            monitor_endpoint: "127.0.0.1:3".to_string(),
            ..Default::default()
        };
        assert_eq!(
            provider().construct_settings(&req),
            ConstructSettings {
                monitor_address: "127.0.0.1:3".to_string(),
                project: "proj".to_string(),
                stack: "dev".to_string(),
                dry_run: true,
            }
        );
    }

    #[test]
    fn construct_falls_back_to_what_the_provider_was_started_with() {
        let mut provider = provider();
        provider.project = "started".to_string();
        let settings = provider.construct_settings(&pulumirpc::ConstructRequest::default());
        assert_eq!(
            settings,
            ConstructSettings {
                monitor_address: "127.0.0.1:2".to_string(),
                project: "started".to_string(),
                stack: String::new(),
                dry_run: false,
            }
        );
    }
}
