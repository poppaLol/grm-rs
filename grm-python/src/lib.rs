#![expect(
    clippy::useless_conversion,
    reason = "PyO3's pymethod wrappers currently expand PyResult returns through redundant conversions"
)]

use std::collections::BTreeMap;
use std::path::PathBuf;

use grm_rs::backend::{BackendIdType, BackendIdentity, GraphBackend};
use grm_rs::{
    apply_neo4j_batch, apply_session_batch, neo4j_edge_create, neo4j_edge_delete, neo4j_edge_find,
    neo4j_edge_update, neo4j_node_create, neo4j_node_delete, neo4j_node_find, neo4j_node_update,
    neo4j_select, Autocommit, DefineEdgeRequest, DefineNodeRequest, DurabilityFormat,
    DurableOperation, EdgeCreateRequest, EdgeDeleteRequest, EdgeFindRequest, EdgeResponse,
    EdgeUpdateRequest, ExplainRequest, FieldSpec, FieldValueType, GraphClient, KernelValue,
    MigrationOperator, Neo4jBackend, Neo4jConfig, NodeCreateRequest, NodeDeleteRequest,
    NodeFindRequest, NodeResponse, NodeUpdateRequest, OrderDirection, OrderSpec, PrimitiveKind,
    ProfileRequest, PropertyPredicate, QueryRequest, QueryTerm, RuntimeField, RuntimeNodeModel,
    RuntimeRelModel, RuntimeRequest, RuntimeResponse, RuntimeSchemaListResponse, RuntimeValueType,
    SelectArguments, SelectCell, SelectRequest, SelectResponse, SessionBatchParams,
    SessionFindResult, SessionState, StoredNode, StoredRel, TraversalDirection, TraversalReturn,
    TraversalStepRequest, WorkspaceCreateOptions,
};
use grm_service_api::{GrpcClientTlsOptions, GrpcWorkspaceClient, GrpcWorkspaceMode};
use pyo3::create_exception;
use pyo3::exceptions::{PyRuntimeError, PyRuntimeWarning, PyTypeError};
use pyo3::prelude::*;
use pyo3::sync::GILOnceCell;
use pyo3::types::{PyAny, PyBytes, PyDict, PyFloat, PyList, PyModule, PyString};
use serde_json::{json, Value};

create_exception!(_grm_rs, PyGrmError, pyo3::exceptions::PyException);

const FIELD_TYPE_EXPECTED: &str =
    "string, int, float, bool, bytes, decimal, date, datetime, duration, or uuid";

#[pyclass(name = "Session")]
struct PySession {
    state: SessionState,
    autocommit: Option<Autocommit>,
}

#[pyclass(name = "Neo4jSession")]
struct PyNeo4jSession {
    client: GraphClient<Neo4jBackend>,
    state: SessionState,
}

#[pyclass(name = "ServiceSession")]
struct PyServiceSession {
    runtime: tokio::runtime::Runtime,
    client: GrpcWorkspaceClient,
}

#[derive(Clone, Copy)]
enum PyServiceWorkspaceFormat {
    Json,
    Binary,
}

#[pymethods]
impl PySession {
    #[new]
    #[pyo3(signature = (*, autocommit=false, autocommit_path=None, autocommit_format="json", format_version=None, operator=None))]
    fn new(
        py: Python<'_>,
        autocommit: bool,
        autocommit_path: Option<String>,
        autocommit_format: &str,
        format_version: Option<u32>,
        operator: Option<String>,
    ) -> PyResult<Self> {
        let target = configure_autocommit(autocommit, autocommit_path, autocommit_format)?;
        let create = match (format_version, operator) {
            (Some(format_version), operator) => Some(WorkspaceCreateOptions {
                format_version,
                operator: operator.map(MigrationOperator::claimed),
            }),
            (None, Some(_)) => {
                return Err(PyTypeError::new_err("operator requires format_version"));
            }
            (None, None) => None,
        };
        if create.is_some() && target.is_none() {
            return Err(PyTypeError::new_err(
                "format_version requires autocommit=True and autocommit_path",
            ));
        }
        let mut state = SessionState::new();
        let autocommit = match target {
            Some((format, path)) if path.exists() => {
                let autocommit = Autocommit::resume(&mut state, format, path).map_err(grm_err)?;
                if let Some(create) = &create {
                    create
                        .ensure_matches(autocommit.storage_format())
                        .map_err(grm_err)?;
                }
                Some(autocommit)
            }
            Some((format, path)) => Some(match &create {
                Some(create) => Autocommit::create_with_options(&mut state, format, path, create)
                    .map_err(grm_err)?,
                None => Autocommit::create(&state, format, path).map_err(grm_err)?,
            }),
            None => None,
        };
        if let Some(warning) = autocommit.as_ref().and_then(Autocommit::unlocked_warning) {
            PyErr::warn_bound(py, &py.get_type_bound::<PyRuntimeWarning>(), &warning, 1)?;
        }
        Ok(Self { state, autocommit })
    }

    /// The storage format version this session saves in: 0 or 1.
    #[getter]
    fn storage_format_version(&self) -> u32 {
        match &self.autocommit {
            Some(autocommit) => autocommit.storage_format().version(),
            None => self.state.storage_format().version(),
        }
    }

    #[getter]
    fn autocommit(&self) -> bool {
        self.autocommit.is_some()
    }

    #[getter]
    fn autocommit_path(&self) -> Option<String> {
        self.autocommit
            .as_ref()
            .map(|target| target.path().display().to_string())
    }

    #[getter]
    fn autocommit_format(&self) -> Option<&'static str> {
        self.autocommit
            .as_ref()
            .map(|target| match target.format() {
                DurabilityFormat::Json => "json",
                DurabilityFormat::Binary => "binary",
            })
    }

    fn node_id_type(&self) -> &'static str {
        backend_id_type_name(self.state.node_id_type())
    }

    fn rel_id_type(&self) -> &'static str {
        backend_id_type_name(self.state.rel_id_type())
    }

    fn capabilities(&self) -> Vec<&'static str> {
        vec![
            "graph",
            "workspace",
            "atomic_batch",
            "non_atomic_batch",
            "traversal",
            "select",
            "explain_profile",
            "persistence",
            "soml_primitive_values",
        ]
    }

    fn model_create(
        &mut self,
        name: &str,
        id_field: &str,
        fields: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        self.recover_failed_save()?;
        let outcome = self
            .state
            .apply_define_node(DefineNodeRequest {
                name: name.to_string(),
                id_field: id_field.to_string(),
                fields: parse_field_specs(fields)?,
            })
            .map_err(grm_err)?;
        self.append_autocommit(&[outcome.durable_op])
            .map_err(grm_err)
    }

    fn link_create(
        &mut self,
        name: &str,
        from_model: &str,
        to_model: &str,
        id_field: &str,
        fields: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        self.recover_failed_save()?;
        let outcome = self
            .state
            .apply_define_edge(DefineEdgeRequest {
                name: name.to_string(),
                from_model: from_model.to_string(),
                to_model: to_model.to_string(),
                id_field: id_field.to_string(),
                fields: parse_field_specs(fields)?,
            })
            .map_err(grm_err)?;
        self.append_autocommit(&[outcome.durable_op])
            .map_err(grm_err)
    }

    fn model_show(&mut self, py: Python<'_>, name: &str) -> PyResult<Option<PyObject>> {
        self.recover_failed_save()?;
        self.state
            .model(name)
            .map(|model| runtime_node_model_to_py(py, model))
            .transpose()
    }

    fn model_list(&mut self, py: Python<'_>) -> PyResult<PyObject> {
        self.recover_failed_save()?;
        let items = PyList::empty_bound(py);
        for model in self.state.model_list() {
            items.append(runtime_node_model_to_py(py, model)?)?;
        }
        Ok(items.into())
    }

    fn link_show(&mut self, py: Python<'_>, name: &str) -> PyResult<Option<PyObject>> {
        self.recover_failed_save()?;
        self.state
            .rel_model(name)
            .map(|model| runtime_rel_model_to_py(py, model))
            .transpose()
    }

    fn link_list(&mut self, py: Python<'_>) -> PyResult<PyObject> {
        self.recover_failed_save()?;
        let items = PyList::empty_bound(py);
        for model in self.state.rel_model_list() {
            items.append(runtime_rel_model_to_py(py, model)?)?;
        }
        Ok(items.into())
    }

    #[pyo3(signature = (model_name, values=None))]
    fn node_create(
        &mut self,
        py: Python<'_>,
        model_name: &str,
        values: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<PyObject> {
        self.recover_failed_save()?;
        let outcome = block_on(
            py,
            self.state.apply_node_create(NodeCreateRequest {
                model: model_name.to_string(),
                props: extract_json_map(values)?,
            }),
        )?;
        self.append_autocommit(&[outcome.durable_op])
            .map_err(grm_err)?;
        stored_node_to_py(py, &outcome.value)
    }

    #[pyo3(signature = (ops, *, atomic=true, response="summary", allow_deletes=false))]
    fn batch(
        &mut self,
        py: Python<'_>,
        ops: &Bound<'_, PyAny>,
        atomic: bool,
        response: &str,
        allow_deletes: bool,
    ) -> PyResult<PyObject> {
        self.recover_failed_save()?;
        let params_value = Value::Object(serde_json::Map::from_iter([
            ("ops".to_string(), py_any_to_json_value(ops)?),
            ("atomic".to_string(), Value::Bool(atomic)),
            ("response".to_string(), Value::String(response.to_string())),
            ("allow_deletes".to_string(), Value::Bool(allow_deletes)),
        ]));
        let params: SessionBatchParams = serde_json::from_value(params_value)
            .map_err(|err| PyTypeError::new_err(format!("invalid batch parameters: {err}")))?;
        let outcome = block_on(py, apply_session_batch(&mut self.state, params))?;
        if outcome.should_persist {
            self.append_autocommit(&outcome.durable_ops)
                .map_err(grm_err)?;
        }
        json_value_to_py(py, &outcome.value)
    }

    #[pyo3(signature = (model_name, node_id, values=None))]
    fn node_update(
        &mut self,
        py: Python<'_>,
        model_name: &str,
        node_id: &Bound<'_, PyAny>,
        values: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<PyObject> {
        self.recover_failed_save()?;
        let id = python_value_to_string(node_id)?;
        let raw_id = self
            .state
            .parse_backend_id(&id, self.state.node_id_type(), "node id")
            .map_err(grm_err)?;
        let outcome = block_on(
            py,
            self.state.apply_node_update(NodeUpdateRequest {
                model: model_name.to_string(),
                id: raw_id,
                props: extract_json_map(values)?,
            }),
        )?;
        self.append_autocommit(&[outcome.durable_op])
            .map_err(grm_err)?;
        stored_node_to_py(py, &outcome.value)
    }

    fn node_delete(
        &mut self,
        py: Python<'_>,
        model_name: &str,
        node_id: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        self.recover_failed_save()?;
        let id = python_value_to_string(node_id)?;
        let raw_id = self
            .state
            .parse_backend_id(&id, self.state.node_id_type(), "node id")
            .map_err(grm_err)?;
        let outcome = block_on(
            py,
            self.state.apply_node_delete(NodeDeleteRequest {
                model: model_name.to_string(),
                id: raw_id,
            }),
        )?;
        self.append_autocommit(&[outcome.durable_op])
            .map_err(grm_err)
    }

    #[pyo3(signature = (model_name, filters=None, *, via=None, end_filters=None, edge_filters=None, return_=None, order=None, limit=None, offset=None))]
    #[expect(
        clippy::too_many_arguments,
        reason = "PyO3 method signature mirrors the Python API keyword arguments"
    )]
    fn node_find(
        &mut self,
        py: Python<'_>,
        model_name: &str,
        filters: Option<&Bound<'_, PyDict>>,
        via: Option<&Bound<'_, PyAny>>,
        end_filters: Option<&Bound<'_, PyDict>>,
        edge_filters: Option<&Bound<'_, PyDict>>,
        return_: Option<&str>,
        order: Option<&str>,
        limit: Option<usize>,
        offset: Option<usize>,
    ) -> PyResult<PyObject> {
        self.recover_failed_save()?;
        let has_structured_query = via.is_some()
            || end_filters.is_some()
            || edge_filters.is_some()
            || return_.is_some()
            || order.is_some()
            || limit.is_some()
            || offset.is_some();

        if !has_structured_query {
            let mut request = NodeFindRequest::from_adapter_filter_values(
                model_name.to_string(),
                extract_json_map(filters)?,
            )
            .map_err(grm_err)?;
            request
                .type_text_filters(self.state.catalog())
                .map_err(grm_err)?;
            let response = match block_on(
                py,
                self.state
                    .execute_runtime(RuntimeRequest::Query(QueryRequest::NodeFind(request))),
            )?
            .response
            {
                RuntimeResponse::Node(NodeResponse::Find(response)) => response,
                _ => {
                    return Err(grm_err(grm_rs::GrmError::NotSupported(
                        "runtime dispatcher returned unexpected node find response",
                    )));
                }
            };
            let items = PyList::empty_bound(py);
            for node in response.nodes {
                items.append(stored_node_to_py(py, &node)?)?;
            }
            return Ok(items.into());
        }

        let mut request = build_node_find_request(
            model_name,
            filters,
            via,
            end_filters,
            edge_filters,
            return_,
            order,
            limit,
            offset,
        )?;
        request
            .type_text_filters(self.state.catalog())
            .map_err(grm_err)?;
        let result = block_on(py, self.state.node_find(request))?;
        let items = PyList::empty_bound(py);
        match result {
            SessionFindResult::Nodes(nodes) => {
                for node in nodes {
                    items.append(stored_node_to_py(py, &node)?)?;
                }
            }
            SessionFindResult::Edges(rels) => {
                for rel in rels {
                    items.append(stored_rel_to_py(py, &rel)?)?;
                }
            }
        }
        Ok(items.into())
    }

    /// Run a typed select and return its rows: `{"columns": [...], "rows":
    /// [[...], ...]}`. The arguments are data; there is no query text.
    #[pyo3(signature = (model_name, filters=None, *, columns, steps=None, order=None, distinct=false, alias=None, id=None, limit=None, offset=None))]
    #[expect(
        clippy::too_many_arguments,
        reason = "PyO3 method signature mirrors the Python API keyword arguments"
    )]
    fn select(
        &mut self,
        py: Python<'_>,
        model_name: &str,
        filters: Option<&Bound<'_, PyDict>>,
        columns: &Bound<'_, PyAny>,
        steps: Option<&Bound<'_, PyAny>>,
        order: Option<&Bound<'_, PyAny>>,
        distinct: bool,
        alias: Option<String>,
        id: Option<i64>,
        limit: Option<u64>,
        offset: Option<u64>,
    ) -> PyResult<PyObject> {
        self.recover_failed_save()?;
        let mut request = build_select_request(
            model_name, filters, columns, steps, order, distinct, alias, id, limit, offset,
        )?;
        request
            .type_text_filters(self.state.catalog())
            .map_err(grm_err)?;
        let response = block_on(py, self.state.select(request))?;
        select_response_to_py(py, &response)
    }

    #[pyo3(signature = (model_name, filters=None, *, via=None, end_filters=None, edge_filters=None, return_=None, order=None, limit=None, offset=None))]
    #[expect(
        clippy::too_many_arguments,
        reason = "PyO3 method signature mirrors the Python API keyword arguments"
    )]
    fn explain_node_find(
        &mut self,
        py: Python<'_>,
        model_name: &str,
        filters: Option<&Bound<'_, PyDict>>,
        via: Option<&Bound<'_, PyAny>>,
        end_filters: Option<&Bound<'_, PyDict>>,
        edge_filters: Option<&Bound<'_, PyDict>>,
        return_: Option<&str>,
        order: Option<&str>,
        limit: Option<usize>,
        offset: Option<usize>,
    ) -> PyResult<PyObject> {
        self.recover_failed_save()?;
        let mut request = build_node_find_request(
            model_name,
            filters,
            via,
            end_filters,
            edge_filters,
            return_,
            order,
            limit,
            offset,
        )?;
        request
            .type_text_filters(self.state.catalog())
            .map_err(grm_err)?;
        let value = self
            .state
            .explain(ExplainRequest {
                query: QueryRequest::NodeFind(request),
            })
            .map_err(grm_err)?;
        json_value_to_py(py, &value)
    }

    #[pyo3(signature = (model_name, filters=None, *, via=None, end_filters=None, edge_filters=None, return_=None, order=None, limit=None, offset=None))]
    #[expect(
        clippy::too_many_arguments,
        reason = "PyO3 method signature mirrors the Python API keyword arguments"
    )]
    fn profile_node_find(
        &mut self,
        py: Python<'_>,
        model_name: &str,
        filters: Option<&Bound<'_, PyDict>>,
        via: Option<&Bound<'_, PyAny>>,
        end_filters: Option<&Bound<'_, PyDict>>,
        edge_filters: Option<&Bound<'_, PyDict>>,
        return_: Option<&str>,
        order: Option<&str>,
        limit: Option<usize>,
        offset: Option<usize>,
    ) -> PyResult<PyObject> {
        self.recover_failed_save()?;
        let mut request = build_node_find_request(
            model_name,
            filters,
            via,
            end_filters,
            edge_filters,
            return_,
            order,
            limit,
            offset,
        )?;
        request
            .type_text_filters(self.state.catalog())
            .map_err(grm_err)?;
        let value = block_on(
            py,
            self.state.profile(ProfileRequest {
                query: QueryRequest::NodeFind(request),
            }),
        )?;
        json_value_to_py(py, &value)
    }

    #[pyo3(signature = (model_name, from_id, to_id, values=None))]
    fn edge_create(
        &mut self,
        py: Python<'_>,
        model_name: &str,
        from_id: &Bound<'_, PyAny>,
        to_id: &Bound<'_, PyAny>,
        values: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<PyObject> {
        self.recover_failed_save()?;
        let from_id = self
            .state
            .parse_backend_id(
                &python_value_to_string(from_id)?,
                self.state.node_id_type(),
                "from node",
            )
            .map_err(grm_err)?;
        let to_id = self
            .state
            .parse_backend_id(
                &python_value_to_string(to_id)?,
                self.state.node_id_type(),
                "to node",
            )
            .map_err(grm_err)?;
        let outcome = block_on(
            py,
            self.state.apply_edge_create(EdgeCreateRequest {
                model: model_name.to_string(),
                from: from_id,
                to: to_id,
                props: extract_json_map(values)?,
            }),
        )?;
        self.append_autocommit(&[outcome.durable_op])
            .map_err(grm_err)?;
        stored_rel_to_py(py, &outcome.value)
    }

    #[pyo3(signature = (model_name, edge_id, values=None))]
    fn edge_update(
        &mut self,
        py: Python<'_>,
        model_name: &str,
        edge_id: &Bound<'_, PyAny>,
        values: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<PyObject> {
        self.recover_failed_save()?;
        let id = python_value_to_string(edge_id)?;
        let raw_id = self
            .state
            .parse_backend_id(&id, self.state.rel_id_type(), "edge id")
            .map_err(grm_err)?;
        let outcome = block_on(
            py,
            self.state.apply_edge_update(EdgeUpdateRequest {
                model: model_name.to_string(),
                id: raw_id,
                props: extract_json_map(values)?,
            }),
        )?;
        self.append_autocommit(&[outcome.durable_op])
            .map_err(grm_err)?;
        stored_rel_to_py(py, &outcome.value)
    }

    fn edge_delete(
        &mut self,
        py: Python<'_>,
        model_name: &str,
        edge_id: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        self.recover_failed_save()?;
        let id = python_value_to_string(edge_id)?;
        let raw_id = self
            .state
            .parse_backend_id(&id, self.state.rel_id_type(), "edge id")
            .map_err(grm_err)?;
        let outcome = block_on(
            py,
            self.state.apply_edge_delete(EdgeDeleteRequest {
                model: model_name.to_string(),
                id: raw_id,
            }),
        )?;
        self.append_autocommit(&[outcome.durable_op])
            .map_err(grm_err)
    }

    #[pyo3(signature = (model_name, filters=None))]
    fn edge_find(
        &mut self,
        py: Python<'_>,
        model_name: &str,
        filters: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<PyObject> {
        self.recover_failed_save()?;
        let mut request = EdgeFindRequest::from_adapter_filter_values(
            model_name.to_string(),
            extract_json_map(filters)?,
        )
        .map_err(grm_err)?;
        request
            .type_text_filters(self.state.catalog())
            .map_err(grm_err)?;
        let response = match block_on(
            py,
            self.state
                .execute_runtime(RuntimeRequest::Query(QueryRequest::EdgeFind(request))),
        )?
        .response
        {
            RuntimeResponse::Edge(EdgeResponse::Find(response)) => response,
            _ => {
                return Err(grm_err(grm_rs::GrmError::NotSupported(
                    "runtime dispatcher returned unexpected edge find response",
                )));
            }
        };
        let items = PyList::empty_bound(py);
        for rel in response.edges {
            items.append(stored_rel_to_py(py, &rel)?)?;
        }
        Ok(items.into())
    }

    #[pyo3(signature = (model_name, filters=None))]
    fn explain_edge_find(
        &mut self,
        py: Python<'_>,
        model_name: &str,
        filters: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<PyObject> {
        self.recover_failed_save()?;
        let terms = build_terms_from_filters(filters)?;
        let value = self
            .state
            .explain_edge_find_terms(model_name, &terms)
            .map_err(grm_err)?;
        json_value_to_py(py, &value)
    }

    #[pyo3(signature = (model_name, filters=None))]
    fn profile_edge_find(
        &mut self,
        py: Python<'_>,
        model_name: &str,
        filters: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<PyObject> {
        self.recover_failed_save()?;
        let terms = build_terms_from_filters(filters)?;
        let value = self
            .state
            .profile_edge_find_terms(model_name, &terms)
            .map_err(grm_err)?;
        json_value_to_py(py, &value)
    }

    fn indexes(&mut self, py: Python<'_>) -> PyResult<PyObject> {
        self.recover_failed_save()?;
        let value = self.state.index_catalog_value();
        json_value_to_py(py, &value)
    }

    fn save_json(&mut self, path: &str) -> PyResult<()> {
        self.recover_failed_save()?;
        self.state.save_to_json(path).map_err(grm_err)
    }

    fn save_binary(&mut self, path: &str) -> PyResult<()> {
        self.recover_failed_save()?;
        self.state.save_to_binary(path).map_err(grm_err)
    }

    fn export_json(&mut self, path: &str) -> PyResult<()> {
        self.recover_failed_save()?;
        self.state.export_to_json(path).map_err(grm_err)
    }

    fn export_dict(&mut self, py: Python<'_>) -> PyResult<PyObject> {
        self.recover_failed_save()?;
        let value = self.state.export_value().map_err(grm_err)?;
        json_value_to_py(py, &value)
    }

    fn load_json(&mut self, path: &str) -> PyResult<()> {
        self.recover_failed_save()?;
        self.state.load_from_json(path).map_err(grm_err)?;
        self.save_all_autocommit().map_err(grm_err)
    }

    fn load_binary(&mut self, path: &str) -> PyResult<()> {
        self.recover_failed_save()?;
        self.state.load_from_binary(path).map_err(grm_err)?;
        self.save_all_autocommit().map_err(grm_err)
    }

    fn import_json(&mut self, path: &str) -> PyResult<()> {
        self.recover_failed_save()?;
        self.state.import_from_json(path).map_err(grm_err)?;
        self.save_all_autocommit().map_err(grm_err)
    }
}

#[pymethods]
impl PyServiceSession {
    #[new]
    #[pyo3(signature = (*, endpoint, workspace_ref, mode="open", workspace_format="binary", tls_ca_cert=None, tls_domain_name=None, tls_client_cert=None, tls_client_key=None, format_version=0))]
    #[expect(
        clippy::too_many_arguments,
        reason = "PyO3 exposes the explicit keyword-only service and TLS configuration surface"
    )]
    fn new(
        _py: Python<'_>,
        endpoint: &str,
        workspace_ref: &str,
        mode: &str,
        workspace_format: &str,
        tls_ca_cert: Option<&str>,
        tls_domain_name: Option<&str>,
        tls_client_cert: Option<&str>,
        tls_client_key: Option<&str>,
        format_version: u32,
    ) -> PyResult<Self> {
        let mode = parse_service_mode(mode)?;
        let format = PyServiceWorkspaceFormat::parse(workspace_format)?;
        let tls = match tls_ca_cert {
            Some(path) => {
                let mut options = GrpcClientTlsOptions::new(path);
                if let Some(domain_name) = tls_domain_name {
                    options = options.with_domain_name(domain_name);
                }
                match (tls_client_cert, tls_client_key) {
                    (Some(cert), Some(key)) => {
                        options = options.with_identity(cert, key);
                    }
                    (None, None) => {}
                    _ => {
                        return Err(PyTypeError::new_err(
                            "tls_client_cert and tls_client_key must both be provided",
                        ));
                    }
                }
                Some(options)
            }
            None if tls_domain_name.is_some()
                || tls_client_cert.is_some()
                || tls_client_key.is_some() =>
            {
                return Err(PyTypeError::new_err(
                    "tls_ca_cert is required when explicit TLS options are provided",
                ));
            }
            None => GrpcClientTlsOptions::from_env().map_err(|err| grm_err(err.into()))?,
        };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|err| PyRuntimeError::new_err(err.to_string()))?;
        let client = match mode {
            PyServiceMode::CreateOrOpen if format_version != 0 => {
                return Err(PyTypeError::new_err(
                    "format_version can only be set with mode='create'; \
                     opening never changes a workspace's format",
                ));
            }
            PyServiceMode::CreateOrOpen => runtime.block_on(
                GrpcWorkspaceClient::connect_create_or_open_with_format_and_tls(
                    endpoint.to_string(),
                    workspace_ref.to_string(),
                    format.into(),
                    tls,
                ),
            ),
            PyServiceMode::Only(mode) => {
                runtime.block_on(GrpcWorkspaceClient::connect_with_format_version_and_tls(
                    endpoint.to_string(),
                    workspace_ref.to_string(),
                    mode,
                    format.into(),
                    format_version,
                    tls,
                ))
            }
        }
        .map_err(service_err)?;
        Ok(Self { runtime, client })
    }

    fn endpoint(&self) -> &str {
        self.client.endpoint()
    }

    fn workspace_ref(&self) -> &str {
        &self.client.workspace_ref().id
    }

    fn node_id_type(&self) -> &'static str {
        "int"
    }

    fn rel_id_type(&self) -> &'static str {
        "int"
    }

    fn capabilities(&self) -> Vec<&'static str> {
        vec![
            "graph",
            "workspace",
            "atomic_batch",
            "non_atomic_batch",
            "traversal",
            "select",
            "explain_profile",
            "soml_primitive_values",
        ]
    }

    fn model_create(
        &mut self,
        _py: Python<'_>,
        name: &str,
        id_field: &str,
        fields: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        self.runtime
            .block_on(self.client.define_node(DefineNodeRequest {
                name: name.to_string(),
                id_field: id_field.to_string(),
                fields: parse_field_specs(fields)?,
            }))
            .map_err(service_err)
            .map(|_| ())
    }

    fn link_create(
        &mut self,
        _py: Python<'_>,
        name: &str,
        from_model: &str,
        to_model: &str,
        id_field: &str,
        fields: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        self.runtime
            .block_on(self.client.define_edge(DefineEdgeRequest {
                name: name.to_string(),
                from_model: from_model.to_string(),
                to_model: to_model.to_string(),
                id_field: id_field.to_string(),
                fields: parse_field_specs(fields)?,
            }))
            .map_err(service_err)
            .map(|_| ())
    }

    fn model_list(&mut self, py: Python<'_>) -> PyResult<PyObject> {
        let schema = self
            .runtime
            .block_on(self.client.schema_list())
            .map_err(service_err)?;
        let items = PyList::empty_bound(py);
        for model in schema.node_models {
            items.append(runtime_node_model_to_py(py, &model)?)?;
        }
        Ok(items.into())
    }

    fn link_list(&mut self, py: Python<'_>) -> PyResult<PyObject> {
        let schema = self
            .runtime
            .block_on(self.client.schema_list())
            .map_err(service_err)?;
        let items = PyList::empty_bound(py);
        for model in schema.edge_models {
            items.append(runtime_rel_model_to_py(py, &model)?)?;
        }
        Ok(items.into())
    }

    #[pyo3(signature = (model_name, values=None))]
    fn node_create(
        &mut self,
        py: Python<'_>,
        model_name: &str,
        values: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<PyObject> {
        let node = self
            .runtime
            .block_on(self.client.create_node(NodeCreateRequest {
                model: model_name.to_string(),
                props: extract_json_map(values)?,
            }))
            .map_err(service_err)?;
        stored_node_to_py(py, &node)
    }

    #[pyo3(signature = (model_name, node_id, values=None))]
    fn node_update(
        &mut self,
        py: Python<'_>,
        model_name: &str,
        node_id: &Bound<'_, PyAny>,
        values: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<PyObject> {
        let node = self
            .runtime
            .block_on(self.client.update_node(NodeUpdateRequest {
                model: model_name.to_string(),
                id: parse_python_i64(node_id, "node id")?,
                props: extract_json_map(values)?,
            }))
            .map_err(service_err)?;
        stored_node_to_py(py, &node)
    }

    fn node_delete(
        &mut self,
        _py: Python<'_>,
        model_name: &str,
        node_id: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        self.runtime
            .block_on(self.client.delete_node(NodeDeleteRequest {
                model: model_name.to_string(),
                id: parse_python_i64(node_id, "node id")?,
            }))
            .map_err(service_err)
            .map(|_| ())
    }

    #[pyo3(signature = (model_name, filters=None, *, via=None, end_filters=None, edge_filters=None, return_=None, order=None, limit=None, offset=None))]
    #[expect(
        clippy::too_many_arguments,
        reason = "PyO3 method signature mirrors the Python API keyword arguments"
    )]
    fn node_find(
        &mut self,
        py: Python<'_>,
        model_name: &str,
        filters: Option<&Bound<'_, PyDict>>,
        via: Option<&Bound<'_, PyAny>>,
        end_filters: Option<&Bound<'_, PyDict>>,
        edge_filters: Option<&Bound<'_, PyDict>>,
        return_: Option<&str>,
        order: Option<&str>,
        limit: Option<usize>,
        offset: Option<usize>,
    ) -> PyResult<PyObject> {
        let mut request = build_node_find_request(
            model_name,
            filters,
            via,
            end_filters,
            edge_filters,
            return_,
            order,
            limit,
            offset,
        )?;
        self.type_node_find_filters(&mut request)?;
        let response = self
            .runtime
            .block_on(self.client.find_node_results(request))
            .map_err(service_err)?;
        let items = PyList::empty_bound(py);
        for node in response.nodes {
            items.append(stored_node_to_py(py, &node)?)?;
        }
        for rel in response.edges {
            items.append(stored_rel_to_py(py, &rel)?)?;
        }
        Ok(items.into())
    }

    /// Run a typed select and return its rows: `{"columns": [...], "rows":
    /// [[...], ...]}`. The arguments are data; there is no query text.
    #[pyo3(signature = (model_name, filters=None, *, columns, steps=None, order=None, distinct=false, alias=None, id=None, limit=None, offset=None))]
    #[expect(
        clippy::too_many_arguments,
        reason = "PyO3 method signature mirrors the Python API keyword arguments"
    )]
    fn select(
        &mut self,
        py: Python<'_>,
        model_name: &str,
        filters: Option<&Bound<'_, PyDict>>,
        columns: &Bound<'_, PyAny>,
        steps: Option<&Bound<'_, PyAny>>,
        order: Option<&Bound<'_, PyAny>>,
        distinct: bool,
        alias: Option<String>,
        id: Option<i64>,
        limit: Option<u64>,
        offset: Option<u64>,
    ) -> PyResult<PyObject> {
        let mut request = build_select_request(
            model_name, filters, columns, steps, order, distinct, alias, id, limit, offset,
        )?;
        // The service accepts typed values only: a filter value given as a
        // plain string is typed here from the declared field types.
        if request.has_text_filters() {
            if let Some(schema) = self.schema_for_typing() {
                request.type_text_filters(&schema).map_err(grm_err)?;
            }
        }
        let response = self
            .runtime
            .block_on(self.client.select(request))
            .map_err(service_err)?;
        select_response_to_py(py, &response)
    }

    #[pyo3(signature = (model_name, filters=None, *, via=None, end_filters=None, edge_filters=None, return_=None, order=None, limit=None, offset=None))]
    #[expect(
        clippy::too_many_arguments,
        reason = "PyO3 method signature mirrors the Python API keyword arguments"
    )]
    fn explain_node_find(
        &mut self,
        py: Python<'_>,
        model_name: &str,
        filters: Option<&Bound<'_, PyDict>>,
        via: Option<&Bound<'_, PyAny>>,
        end_filters: Option<&Bound<'_, PyDict>>,
        edge_filters: Option<&Bound<'_, PyDict>>,
        return_: Option<&str>,
        order: Option<&str>,
        limit: Option<usize>,
        offset: Option<usize>,
    ) -> PyResult<PyObject> {
        let mut request = build_node_find_request(
            model_name,
            filters,
            via,
            end_filters,
            edge_filters,
            return_,
            order,
            limit,
            offset,
        )?;
        self.type_node_find_filters(&mut request)?;
        let response = self
            .runtime
            .block_on(self.client.explain(ExplainRequest {
                query: QueryRequest::NodeFind(request),
            }))
            .map_err(service_err)?;
        json_value_to_py(
            py,
            &service_explain_value("node.find", model_name, response),
        )
    }

    #[pyo3(signature = (model_name, filters=None, *, via=None, end_filters=None, edge_filters=None, return_=None, order=None, limit=None, offset=None))]
    #[expect(
        clippy::too_many_arguments,
        reason = "PyO3 method signature mirrors the Python API keyword arguments"
    )]
    fn profile_node_find(
        &mut self,
        py: Python<'_>,
        model_name: &str,
        filters: Option<&Bound<'_, PyDict>>,
        via: Option<&Bound<'_, PyAny>>,
        end_filters: Option<&Bound<'_, PyDict>>,
        edge_filters: Option<&Bound<'_, PyDict>>,
        return_: Option<&str>,
        order: Option<&str>,
        limit: Option<usize>,
        offset: Option<usize>,
    ) -> PyResult<PyObject> {
        let mut request = build_node_find_request(
            model_name,
            filters,
            via,
            end_filters,
            edge_filters,
            return_,
            order,
            limit,
            offset,
        )?;
        self.type_node_find_filters(&mut request)?;
        let response = self
            .runtime
            .block_on(self.client.profile(ProfileRequest {
                query: QueryRequest::NodeFind(request),
            }))
            .map_err(service_err)?;
        json_value_to_py(
            py,
            &service_profile_value("node.find", model_name, response)?,
        )
    }

    #[pyo3(signature = (model_name, from_id, to_id, values=None))]
    fn edge_create(
        &mut self,
        py: Python<'_>,
        model_name: &str,
        from_id: &Bound<'_, PyAny>,
        to_id: &Bound<'_, PyAny>,
        values: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<PyObject> {
        let edge = self
            .runtime
            .block_on(self.client.create_edge(EdgeCreateRequest {
                model: model_name.to_string(),
                from: parse_python_i64(from_id, "from node")?,
                to: parse_python_i64(to_id, "to node")?,
                props: extract_json_map(values)?,
            }))
            .map_err(service_err)?;
        stored_rel_to_py(py, &edge)
    }

    #[pyo3(signature = (model_name, edge_id, values=None))]
    fn edge_update(
        &mut self,
        py: Python<'_>,
        model_name: &str,
        edge_id: &Bound<'_, PyAny>,
        values: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<PyObject> {
        let edge = self
            .runtime
            .block_on(self.client.update_edge(EdgeUpdateRequest {
                model: model_name.to_string(),
                id: parse_python_i64(edge_id, "edge id")?,
                props: extract_json_map(values)?,
            }))
            .map_err(service_err)?;
        stored_rel_to_py(py, &edge)
    }

    fn edge_delete(
        &mut self,
        _py: Python<'_>,
        model_name: &str,
        edge_id: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        self.runtime
            .block_on(self.client.delete_edge(EdgeDeleteRequest {
                model: model_name.to_string(),
                id: parse_python_i64(edge_id, "edge id")?,
            }))
            .map_err(service_err)
            .map(|_| ())
    }

    #[pyo3(signature = (model_name, filters=None))]
    fn edge_find(
        &mut self,
        py: Python<'_>,
        model_name: &str,
        filters: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<PyObject> {
        let mut request =
            EdgeFindRequest::from_adapter_filter_values(model_name, extract_json_map(filters)?)
                .map_err(grm_err)?;
        if request.has_text_filters() {
            if let Some(schema) = self.schema_for_typing() {
                request.type_text_filters(&schema).map_err(grm_err)?;
            }
        }
        let response = self
            .runtime
            .block_on(self.client.find_edges(request))
            .map_err(service_err)?;
        let items = PyList::empty_bound(py);
        for edge in response.edges {
            items.append(stored_rel_to_py(py, &edge)?)?;
        }
        Ok(items.into())
    }

    #[pyo3(signature = (ops, *, atomic=true, response="summary", allow_deletes=false))]
    fn batch(
        &mut self,
        py: Python<'_>,
        ops: &Bound<'_, PyAny>,
        atomic: bool,
        response: &str,
        allow_deletes: bool,
    ) -> PyResult<PyObject> {
        let params_value = Value::Object(serde_json::Map::from_iter([
            ("ops".to_string(), py_any_to_json_value(ops)?),
            ("atomic".to_string(), Value::Bool(atomic)),
            ("response".to_string(), Value::String(response.to_string())),
            ("allow_deletes".to_string(), Value::Bool(allow_deletes)),
        ]));
        let params: SessionBatchParams = serde_json::from_value(params_value)
            .map_err(|err| PyTypeError::new_err(format!("invalid batch parameters: {err}")))?;
        let outcome = self
            .runtime
            .block_on(self.client.apply_batch(params))
            .map_err(service_err)?;
        json_value_to_py(py, &outcome.value)
    }
}

impl PyServiceSession {
    /// The schema as the service holds it now, to type filter text against.
    /// It is read for each find that holds text and not kept, so it is never
    /// stale. When it cannot be read (for example a principal without
    /// schema-inspect permission) the filters are sent as they are and the
    /// service answers under its strict contract.
    fn schema_for_typing(&mut self) -> Option<RuntimeSchemaListResponse> {
        self.runtime.block_on(self.client.schema_list()).ok()
    }

    /// Types the filter values of a `node.find` given as plain strings from
    /// the declared field types: the service accepts typed values only.
    fn type_node_find_filters(&mut self, request: &mut NodeFindRequest) -> PyResult<()> {
        if request.has_text_filters() {
            if let Some(schema) = self.schema_for_typing() {
                request.type_text_filters(&schema).map_err(grm_err)?;
            }
        }
        Ok(())
    }
}

#[pymethods]
impl PyNeo4jSession {
    #[new]
    #[pyo3(signature = (*, uri, user, password))]
    fn new(py: Python<'_>, uri: &str, user: &str, password: &str) -> PyResult<Self> {
        let backend = block_on(
            py,
            grm_rs::connect_neo4j_backend(Neo4jConfig {
                uri: uri.to_string(),
                user: user.to_string(),
                password: password.to_string(),
            }),
        )?;
        Ok(Self {
            client: GraphClient::new(backend),
            state: SessionState::new(),
        })
    }

    fn node_id_type(&self) -> &'static str {
        backend_id_type_name(self.client.backend().node_id_type())
    }

    fn rel_id_type(&self) -> &'static str {
        backend_id_type_name(self.client.backend().rel_id_type())
    }

    fn capabilities(&self) -> Vec<&'static str> {
        vec!["graph", "atomic_batch", "neo4j_native_query"]
    }

    #[pyo3(signature = (query_text, params=None))]
    fn execute_query(
        &self,
        py: Python<'_>,
        query_text: &str,
        params: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<usize> {
        let params = py_dict_to_json_object(params)?;
        let result = block_on(py, self.client.backend().execute_query(query_text, params))?;
        Ok(result.rows.len())
    }

    /// Run a native query and return its rows, each a list of the row's
    /// values: a scalar as its Python value, a node or relationship as the
    /// dict the other session methods return.
    #[pyo3(signature = (query_text, params=None))]
    fn execute_query_rows(
        &self,
        py: Python<'_>,
        query_text: &str,
        params: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<PyObject> {
        let params = py_dict_to_json_object(params)?;
        let result = block_on(py, self.client.backend().execute_query(query_text, params))?;
        let rows = PyList::empty_bound(py);
        for row in &result.rows {
            let values = PyList::empty_bound(py);
            for value in row.values.values() {
                values.append(kernel_value_to_py(py, value)?)?;
            }
            rows.append(values)?;
        }
        Ok(rows.into())
    }

    fn model_create(
        &mut self,
        name: &str,
        id_field: &str,
        fields: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        let model = RuntimeNodeModel::new(
            name,
            id_field,
            self.client.backend().node_id_type(),
            parse_fields(fields)?,
        )
        .map_err(grm_err)?;
        self.state.register_model(model).map_err(grm_err)
    }

    fn link_create(
        &mut self,
        name: &str,
        from_model: &str,
        to_model: &str,
        id_field: &str,
        fields: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        if self.state.catalog().get_node_model(from_model).is_none() {
            return Err(grm_err(grm_rs::GrmError::NotFound));
        }
        if self.state.catalog().get_node_model(to_model).is_none() {
            return Err(grm_err(grm_rs::GrmError::NotFound));
        }
        let model = RuntimeRelModel::new(
            name,
            from_model,
            to_model,
            id_field,
            self.client.backend().rel_id_type(),
            parse_fields(fields)?,
        )
        .map_err(grm_err)?;
        self.state.register_rel_model(model).map_err(grm_err)
    }

    fn model_list(&self, py: Python<'_>) -> PyResult<PyObject> {
        let items = PyList::empty_bound(py);
        for model in self.state.model_list() {
            items.append(runtime_node_model_to_py(py, model)?)?;
        }
        Ok(items.into())
    }

    fn link_list(&self, py: Python<'_>) -> PyResult<PyObject> {
        let items = PyList::empty_bound(py);
        for model in self.state.rel_model_list() {
            items.append(runtime_rel_model_to_py(py, model)?)?;
        }
        Ok(items.into())
    }

    #[pyo3(signature = (model_name, values=None))]
    fn node_create(
        &self,
        py: Python<'_>,
        model_name: &str,
        values: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<PyObject> {
        let node = block_on(
            py,
            neo4j_node_create(
                &self.client,
                &self.state,
                NodeCreateRequest {
                    model: model_name.to_string(),
                    props: extract_backend_json_map(values)?,
                },
            ),
        )?;
        stored_node_to_py(py, &node)
    }

    #[pyo3(signature = (model_name, filters=None))]
    fn node_find(
        &self,
        py: Python<'_>,
        model_name: &str,
        filters: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<PyObject> {
        let mut request = NodeFindRequest::from_adapter_filter_values(
            model_name.to_string(),
            extract_backend_json_map(filters)?,
        )
        .map_err(grm_err)?;
        request
            .type_text_filters(self.state.catalog())
            .map_err(grm_err)?;
        let nodes = block_on(py, neo4j_node_find(&self.client, &self.state, request))?;
        let items = PyList::empty_bound(py);
        for node in nodes {
            items.append(stored_node_to_py(py, &node)?)?;
        }
        Ok(items.into())
    }

    /// A select against Neo4j. The backend does not support it and says so;
    /// nothing is sent to Neo4j.
    #[pyo3(signature = (model_name, filters=None, *, columns, steps=None, order=None, distinct=false, alias=None, id=None, limit=None, offset=None))]
    #[expect(
        clippy::too_many_arguments,
        reason = "PyO3 method signature mirrors the Python API keyword arguments"
    )]
    fn select(
        &self,
        py: Python<'_>,
        model_name: &str,
        filters: Option<&Bound<'_, PyDict>>,
        columns: &Bound<'_, PyAny>,
        steps: Option<&Bound<'_, PyAny>>,
        order: Option<&Bound<'_, PyAny>>,
        distinct: bool,
        alias: Option<String>,
        id: Option<i64>,
        limit: Option<u64>,
        offset: Option<u64>,
    ) -> PyResult<PyObject> {
        let request = build_select_request(
            model_name, filters, columns, steps, order, distinct, alias, id, limit, offset,
        )?;
        let response = block_on(py, neo4j_select(&self.client, &self.state, request))?;
        select_response_to_py(py, &response)
    }

    #[pyo3(signature = (model_name, from_id, to_id, values=None))]
    fn edge_create(
        &self,
        py: Python<'_>,
        model_name: &str,
        from_id: &Bound<'_, PyAny>,
        to_id: &Bound<'_, PyAny>,
        values: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<PyObject> {
        let from_id = python_value_to_string(from_id)?
            .parse::<i64>()
            .map_err(|_| PyTypeError::new_err("from_id must be an int for Neo4jSession"))?;
        let to_id = python_value_to_string(to_id)?
            .parse::<i64>()
            .map_err(|_| PyTypeError::new_err("to_id must be an int for Neo4jSession"))?;
        let rel = block_on(
            py,
            neo4j_edge_create(
                &self.client,
                &self.state,
                EdgeCreateRequest {
                    model: model_name.to_string(),
                    from: from_id,
                    to: to_id,
                    props: extract_backend_json_map(values)?,
                },
            ),
        )?;
        stored_rel_to_py(py, &rel)
    }

    #[pyo3(signature = (model_name, node_id, values=None))]
    fn node_update(
        &self,
        py: Python<'_>,
        model_name: &str,
        node_id: i64,
        values: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<PyObject> {
        let node = block_on(
            py,
            neo4j_node_update(
                &self.client,
                &self.state,
                NodeUpdateRequest {
                    model: model_name.to_string(),
                    id: node_id,
                    props: extract_backend_json_map(values)?,
                },
            ),
        )?;
        stored_node_to_py(py, &node)
    }

    fn node_delete(&self, py: Python<'_>, model_name: &str, node_id: i64) -> PyResult<()> {
        block_on(
            py,
            neo4j_node_delete(
                &self.client,
                &self.state,
                NodeDeleteRequest {
                    model: model_name.to_string(),
                    id: node_id,
                },
            ),
        )
    }

    #[pyo3(signature = (model_name, filters=None))]
    fn edge_find(
        &self,
        py: Python<'_>,
        model_name: &str,
        filters: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<PyObject> {
        let mut request = EdgeFindRequest::from_adapter_filter_values(
            model_name.to_string(),
            extract_backend_json_map(filters)?,
        )
        .map_err(grm_err)?;
        request
            .type_text_filters(self.state.catalog())
            .map_err(grm_err)?;
        let edges = block_on(py, neo4j_edge_find(&self.client, &self.state, request))?;
        let items = PyList::empty_bound(py);
        for edge in edges {
            items.append(stored_rel_to_py(py, &edge)?)?;
        }
        Ok(items.into())
    }

    #[pyo3(signature = (model_name, edge_id, values=None))]
    fn edge_update(
        &self,
        py: Python<'_>,
        model_name: &str,
        edge_id: i64,
        values: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<PyObject> {
        let edge = block_on(
            py,
            neo4j_edge_update(
                &self.client,
                &self.state,
                EdgeUpdateRequest {
                    model: model_name.to_string(),
                    id: edge_id,
                    props: extract_backend_json_map(values)?,
                },
            ),
        )?;
        stored_rel_to_py(py, &edge)
    }

    fn edge_delete(&self, py: Python<'_>, model_name: &str, edge_id: i64) -> PyResult<()> {
        block_on(
            py,
            neo4j_edge_delete(
                &self.client,
                &self.state,
                EdgeDeleteRequest {
                    model: model_name.to_string(),
                    id: edge_id,
                },
            ),
        )
    }

    #[pyo3(signature = (ops, *, atomic=true, response="summary", allow_deletes=false))]
    fn batch(
        &mut self,
        py: Python<'_>,
        ops: &Bound<'_, PyAny>,
        atomic: bool,
        response: &str,
        allow_deletes: bool,
    ) -> PyResult<PyObject> {
        let params_value = Value::Object(serde_json::Map::from_iter([
            ("ops".to_string(), py_any_to_backend_json_value(ops)?),
            ("atomic".to_string(), Value::Bool(atomic)),
            ("response".to_string(), Value::String(response.to_string())),
            ("allow_deletes".to_string(), Value::Bool(allow_deletes)),
        ]));
        let params: SessionBatchParams = serde_json::from_value(params_value)
            .map_err(|err| PyTypeError::new_err(format!("invalid batch parameters: {err}")))?;
        let outcome = block_on(py, apply_neo4j_batch(&self.client, &mut self.state, params))?;
        json_value_to_py(py, &outcome.value)
    }
}

impl PySession {
    /// Reload the session if the last autocommit save failed, so that no call reads
    /// or builds on a change that was not saved. Every method that uses the graph or
    /// schema must call this first.
    fn recover_failed_save(&mut self) -> PyResult<()> {
        if let Some(autocommit) = &mut self.autocommit {
            autocommit.recover(&mut self.state).map_err(grm_err)?;
        }
        Ok(())
    }

    fn append_autocommit(&mut self, ops: &[DurableOperation]) -> grm_rs::Result<()> {
        match &mut self.autocommit {
            Some(autocommit) => autocommit.append(&self.state, ops),
            None => Ok(()),
        }
    }

    fn save_all_autocommit(&mut self) -> grm_rs::Result<()> {
        match &mut self.autocommit {
            Some(autocommit) => autocommit.save_all(&mut self.state),
            None => Ok(()),
        }
    }
}

fn block_on<F, T>(_py: Python<'_>, work: F) -> PyResult<T>
where
    F: std::future::Future<Output = grm_rs::Result<T>>,
{
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|err| PyRuntimeError::new_err(err.to_string()))?;
    runtime.block_on(work).map_err(grm_err)
}

fn service_err(err: grm_service_api::GrpcWorkspaceClientError) -> PyErr {
    PyGrmError::new_err(err.to_string())
}

fn service_explain_value(
    command: &str,
    target: &str,
    response: grm_service_api::proto::ExplainResponse,
) -> Value {
    json!({
        "command": command,
        "target": target,
        "plan": {
            "kind": response.plan_kind,
            "steps": response.steps,
            "text": response.steps.join("\n"),
            "indexes": response.indexes,
        },
    })
}

fn service_profile_value(
    command: &str,
    target: &str,
    response: grm_service_api::proto::ProfileResponse,
) -> PyResult<Value> {
    let plan = response
        .plan
        .ok_or_else(|| PyRuntimeError::new_err("service profile response is missing plan"))?;
    Ok(json!({
        "command": command,
        "target": target,
        "plan": service_explain_value(command, target, plan)["plan"].clone(),
        "result_rows": response.row_count,
        "elapsed": {
            "micros": response.elapsed_micros,
            "display": format!("{}us", response.elapsed_micros),
        },
        "per_step_metrics": Value::Null,
    }))
}

impl PyServiceWorkspaceFormat {
    fn parse(raw: &str) -> PyResult<Self> {
        match raw {
            "json" => Ok(Self::Json),
            "bin" | "binary" => Ok(Self::Binary),
            other => Err(PyTypeError::new_err(format!(
                "unsupported workspace_format '{other}', expected 'binary' or 'json'"
            ))),
        }
    }
}

impl From<PyServiceWorkspaceFormat> for grm_service_api::DurabilityFormat {
    fn from(format: PyServiceWorkspaceFormat) -> Self {
        match format {
            PyServiceWorkspaceFormat::Json => Self::Json,
            PyServiceWorkspaceFormat::Binary => Self::Binary,
        }
    }
}

/// How a `ServiceSession` reaches its workspace: one request, or a create
/// that falls back to an open when the workspace is already there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PyServiceMode {
    Only(GrpcWorkspaceMode),
    CreateOrOpen,
}

fn parse_service_mode(raw: &str) -> PyResult<PyServiceMode> {
    match raw {
        "create" => Ok(PyServiceMode::Only(GrpcWorkspaceMode::Create)),
        "open" => Ok(PyServiceMode::Only(GrpcWorkspaceMode::Open)),
        "create-or-open" | "create_or_open" => Ok(PyServiceMode::CreateOrOpen),
        other => Err(PyTypeError::new_err(format!(
            "unsupported mode '{other}', expected 'create', 'create-or-open', or 'open'"
        ))),
    }
}

fn parse_python_i64(value: &Bound<'_, PyAny>, name: &str) -> PyResult<i64> {
    python_value_to_string(value)?
        .parse::<i64>()
        .map_err(|_| PyTypeError::new_err(format!("{name} must be an integer")))
}

fn parse_fields(fields: &Bound<'_, PyAny>) -> PyResult<Vec<RuntimeField>> {
    let mut parsed = Vec::new();
    for item in fields.iter()? {
        let item = item?;
        let field = item.downcast::<PyDict>().map_err(|_| {
            PyTypeError::new_err(
                "field definitions must be dicts with 'name', 'type', and 'required' keys",
            )
        })?;
        let name = required_string(field, "name")?;
        let field_type = required_string(field, "type")?;
        let value_type = RuntimeValueType::parse_keyword(&field_type).ok_or_else(|| {
            PyTypeError::new_err(format!(
                "unsupported field type '{field_type}', expected one of: {FIELD_TYPE_EXPECTED}"
            ))
        })?;
        let required = required_bool(field, "required")?;
        parsed.push(RuntimeField {
            name,
            value_type,
            required,
        });
    }
    Ok(parsed)
}

fn parse_field_specs(fields: &Bound<'_, PyAny>) -> PyResult<Vec<FieldSpec>> {
    let mut parsed = Vec::new();
    for item in fields.iter()? {
        let item = item?;
        let field = item.downcast::<PyDict>().map_err(|_| {
            PyTypeError::new_err(
                "field definitions must be dicts with 'name', 'type', and 'required' keys",
            )
        })?;
        let name = required_string(field, "name")?;
        let field_type = required_string(field, "type")?;
        let value_type = parse_field_value_type(&field_type).ok_or_else(|| {
            PyTypeError::new_err(format!(
                "unsupported field type '{field_type}', expected one of: {FIELD_TYPE_EXPECTED}"
            ))
        })?;
        let required = required_bool(field, "required")?;
        parsed.push(FieldSpec {
            name,
            value_type,
            required,
        });
    }
    Ok(parsed)
}

fn parse_field_value_type(raw: &str) -> Option<FieldValueType> {
    match raw {
        "string" => Some(FieldValueType::String),
        "int" => Some(FieldValueType::Int),
        "float" => Some(FieldValueType::Float),
        "bool" => Some(FieldValueType::Bool),
        "bytes" => Some(FieldValueType::Bytes),
        "decimal" => Some(FieldValueType::Decimal),
        "date" => Some(FieldValueType::Date),
        "datetime" => Some(FieldValueType::DateTime),
        "duration" => Some(FieldValueType::Duration),
        "uuid" => Some(FieldValueType::Uuid),
        _ => None,
    }
}

fn configure_autocommit(
    autocommit: bool,
    autocommit_path: Option<String>,
    autocommit_format: &str,
) -> PyResult<Option<(DurabilityFormat, PathBuf)>> {
    if !autocommit {
        return Ok(None);
    }

    let path = autocommit_path.ok_or_else(|| {
        PyTypeError::new_err("autocommit_path is required when autocommit is enabled")
    })?;
    let format = match autocommit_format {
        "json" => DurabilityFormat::Json,
        "binary" | "bin" => DurabilityFormat::Binary,
        _ => {
            return Err(PyTypeError::new_err(
                "autocommit_format must be 'json' or 'binary'",
            ));
        }
    };

    Ok(Some((format, PathBuf::from(path))))
}

fn required_string(dict: &Bound<'_, PyDict>, key: &str) -> PyResult<String> {
    let value = dict
        .get_item(key)?
        .ok_or_else(|| PyTypeError::new_err(format!("missing required key '{key}'")))?;
    value
        .extract::<String>()
        .map_err(|_| PyTypeError::new_err(format!("field '{key}' must be a string")))
}

fn required_bool(dict: &Bound<'_, PyDict>, key: &str) -> PyResult<bool> {
    let value = dict
        .get_item(key)?
        .ok_or_else(|| PyTypeError::new_err(format!("missing required key '{key}'")))?;
    value
        .extract::<bool>()
        .map_err(|_| PyTypeError::new_err(format!("field '{key}' must be a bool")))
}

fn extract_string_map(input: Option<&Bound<'_, PyDict>>) -> PyResult<BTreeMap<String, String>> {
    let mut values = BTreeMap::new();
    let Some(input) = input else {
        return Ok(values);
    };

    for (key, value) in input {
        let key = key
            .extract::<String>()
            .map_err(|_| PyTypeError::new_err("mapping keys must be strings"))?;
        let text = match native_typed_text(&value)? {
            Some((kind, text)) => canonical_typed_text(kind, &text)?,
            None => python_value_to_string(&value)?,
        };
        values.insert(key, text);
    }

    Ok(values)
}

/// The properties or filters of a workspace session request. A value may be
/// one of Python's own typed values; see [`native_typed_text`].
fn extract_json_map(input: Option<&Bound<'_, PyDict>>) -> PyResult<BTreeMap<String, Value>> {
    extract_json_map_with(input, NativeValues::Typed)
}

/// The properties or filters of a request to a backend that takes no native
/// Python typed values.
fn extract_backend_json_map(
    input: Option<&Bound<'_, PyDict>>,
) -> PyResult<BTreeMap<String, Value>> {
    extract_json_map_with(input, NativeValues::NotSupported)
}

fn extract_json_map_with(
    input: Option<&Bound<'_, PyDict>>,
    natives: NativeValues,
) -> PyResult<BTreeMap<String, Value>> {
    let mut values = BTreeMap::new();
    let Some(input) = input else {
        return Ok(values);
    };

    for (key, value) in input {
        let key = key
            .extract::<String>()
            .map_err(|_| PyTypeError::new_err("mapping keys must be strings"))?;
        values.insert(key, py_to_json_value(&value, natives)?);
    }

    Ok(values)
}

#[expect(
    clippy::too_many_arguments,
    reason = "keeps Python node_find keyword handling explicit and close to the PyO3 signature"
)]
fn build_node_find_request(
    model_name: &str,
    filters: Option<&Bound<'_, PyDict>>,
    via: Option<&Bound<'_, PyAny>>,
    end_filters: Option<&Bound<'_, PyDict>>,
    edge_filters: Option<&Bound<'_, PyDict>>,
    return_: Option<&str>,
    order: Option<&str>,
    limit: Option<usize>,
    offset: Option<usize>,
) -> PyResult<NodeFindRequest> {
    Ok(NodeFindRequest {
        model: model_name.to_string(),
        predicates: collect_filter_predicates(filters)?,
        end_predicates: collect_filter_predicates(end_filters)?,
        edge_predicates: collect_filter_predicates(edge_filters)?,
        traversals: collect_via_steps(via)?,
        order: parse_python_order(order)?,
        limit,
        offset,
        id: None,
        return_mode: return_.map(parse_python_return).transpose()?,
    })
}

/// The typed request a `select` call writes. The keyword arguments are put
/// together as `grm_rs::SelectArguments` and read by the core, so Python
/// accepts exactly what the other structured surfaces accept. Filter values
/// may be Python's own typed values.
#[expect(
    clippy::too_many_arguments,
    reason = "keeps Python select keyword handling explicit and close to the PyO3 signature"
)]
fn build_select_request(
    model_name: &str,
    filters: Option<&Bound<'_, PyDict>>,
    columns: &Bound<'_, PyAny>,
    steps: Option<&Bound<'_, PyAny>>,
    order: Option<&Bound<'_, PyAny>>,
    distinct: bool,
    alias: Option<String>,
    id: Option<i64>,
    limit: Option<u64>,
    offset: Option<u64>,
) -> PyResult<SelectRequest> {
    let mut arguments = serde_json::Map::new();
    arguments.insert("model".into(), json!(model_name));
    arguments.insert("alias".into(), json!(alias));
    arguments.insert("id".into(), json!(id));
    arguments.insert(
        "filters".into(),
        Value::Object(extract_json_map(filters)?.into_iter().collect()),
    );
    arguments.insert(
        "steps".into(),
        select_sequence(steps, "steps", "'dir', 'link' and 'model'")?,
    );
    arguments.insert(
        "columns".into(),
        select_sequence(Some(columns), "columns", "'var', 'field' and 'name'")?,
    );
    arguments.insert(
        "order".into(),
        select_sequence(order, "order", "'column', or 'var' and 'field'")?,
    );
    arguments.insert("distinct".into(), json!(distinct));
    arguments.insert("limit".into(), json!(limit));
    arguments.insert("offset".into(), json!(offset));
    SelectArguments::from_json(Value::Object(arguments))
        .and_then(SelectArguments::into_request)
        .map_err(select_argument_err)
}

/// A mistake in the shape of a select's arguments is a `TypeError`, as a
/// mistake in a find's `via` is.
fn select_argument_err(err: grm_rs::GrmError) -> PyErr {
    match err {
        grm_rs::GrmError::Constraint(message) => PyTypeError::new_err(message),
        other => grm_err(other),
    }
}

/// One list argument of a select, each entry a dict.
fn select_sequence(value: Option<&Bound<'_, PyAny>>, name: &str, keys: &str) -> PyResult<Value> {
    let mut items = Vec::new();
    let Some(value) = value else {
        return Ok(Value::Array(items));
    };
    let wrong = || PyTypeError::new_err(format!("{name} must be a list of dicts with {keys} keys"));
    if value.is_instance_of::<PyString>() || value.is_instance_of::<PyDict>() {
        return Err(wrong());
    }
    for item in value.iter().map_err(|_| wrong())? {
        let item = item?;
        if !item.is_instance_of::<PyDict>() {
            return Err(wrong());
        }
        items.push(py_any_to_json_value(&item)?);
    }
    Ok(Value::Array(items))
}

/// A select's rows as Python values: `columns`, each a dict with its `name`,
/// its `kind` and the `model` or `type` it holds, and `rows`, each a list of
/// cells in column order. A node or an edge is the dict a find returns, a
/// value is the value as it stands inside a record, and a field the record
/// does not hold is `None`.
fn select_response_to_py(py: Python<'_>, response: &SelectResponse) -> PyResult<PyObject> {
    let columns = PyList::empty_bound(py);
    for column in &response.columns {
        columns.append(json_value_to_py(py, &column.to_plain_json())?)?;
    }
    let rows = PyList::empty_bound(py);
    for row in &response.rows {
        let cells = PyList::empty_bound(py);
        for cell in row {
            cells.append(match cell {
                SelectCell::Node(node) => stored_node_to_py(py, node)?,
                SelectCell::Edge(edge) => stored_rel_to_py(py, edge)?,
                SelectCell::Value(value) => json_value_to_py(py, value)?,
                SelectCell::Null => py.None(),
            })?;
        }
        rows.append(cells)?;
    }
    let result = PyDict::new_bound(py);
    result.set_item("columns", columns)?;
    result.set_item("rows", rows)?;
    Ok(result.into())
}

fn collect_filter_predicates(
    filters: Option<&Bound<'_, PyDict>>,
) -> PyResult<Vec<PropertyPredicate>> {
    let mut predicates = Vec::new();
    let Some(filters) = filters else {
        return Ok(predicates);
    };

    for (key, value) in filters {
        let raw_key = key
            .extract::<String>()
            .map_err(|_| PyTypeError::new_err("mapping keys must be strings"))?;
        let (field, op) = grm_rs::split_filter_key(&raw_key);
        predicates.push(PropertyPredicate {
            field: field.to_string(),
            op,
            value: py_any_to_json_value(&value)?,
        });
    }
    Ok(predicates)
}

fn build_terms_from_filters(filters: Option<&Bound<'_, PyDict>>) -> PyResult<Vec<QueryTerm>> {
    let mut terms = Vec::new();
    for (key, value) in extract_string_map(filters)? {
        terms.push(QueryTerm { key, value });
    }
    Ok(terms)
}

fn collect_via_steps(via: Option<&Bound<'_, PyAny>>) -> PyResult<Vec<TraversalStepRequest>> {
    let mut steps = Vec::new();
    let Some(via) = via else {
        return Ok(steps);
    };

    for item in via.iter().map_err(|_| {
        PyTypeError::new_err("via must be a list of dicts with 'dir', 'link', and 'model' keys")
    })? {
        let item = item?;
        let step = item.downcast::<PyDict>().map_err(|_| {
            PyTypeError::new_err("via entries must be dicts with 'dir', 'link', and 'model' keys")
        })?;
        let direction = required_traversal_string(step, "dir")?;
        let link = required_traversal_string(step, "link")?;
        let model = required_traversal_string(step, "model")?;
        steps.push(TraversalStepRequest {
            direction: parse_python_direction(&direction)?,
            edge_model: if link == "*" { None } else { Some(link) },
            end_model: model,
        });
    }

    Ok(steps)
}

fn parse_python_direction(raw: &str) -> PyResult<TraversalDirection> {
    match raw {
        "out" | "outgoing" => Ok(TraversalDirection::Out),
        "in" | "incoming" => Ok(TraversalDirection::In),
        "both" => Ok(TraversalDirection::Both),
        _ => Err(PyTypeError::new_err(
            "via direction must be one of: out, in, both",
        )),
    }
}

fn parse_python_return(raw: &str) -> PyResult<TraversalReturn> {
    match raw {
        "end" => Ok(TraversalReturn::End),
        "root" => Ok(TraversalReturn::Root),
        "edge" | "rel" => Ok(TraversalReturn::Edge),
        _ => Err(PyTypeError::new_err(
            "return must be one of: root, end, edge",
        )),
    }
}

fn parse_python_order(raw: Option<&str>) -> PyResult<Vec<OrderSpec>> {
    let Some(raw) = raw else {
        return Ok(Vec::new());
    };
    let mut order = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for segment in raw.split(',') {
        let Some((field, direction)) = segment.split_once(':') else {
            return Err(PyTypeError::new_err(
                "order must use order=<field>:asc|desc[,<field>:asc|desc ...]",
            ));
        };
        if !seen.insert(field.to_string()) {
            return Err(PyTypeError::new_err(format!(
                "duplicate order field '{field}'"
            )));
        }
        let direction = match direction {
            "asc" => OrderDirection::Asc,
            "desc" => OrderDirection::Desc,
            _ => return Err(PyTypeError::new_err("order direction must be asc or desc")),
        };
        order.push(OrderSpec {
            field: field.to_string(),
            direction,
        });
    }
    Ok(order)
}

fn required_traversal_string(dict: &Bound<'_, PyDict>, key: &str) -> PyResult<String> {
    let value = dict
        .get_item(key)?
        .ok_or_else(|| PyTypeError::new_err(format!("via entries require key '{key}'")))?;
    value
        .extract::<String>()
        .map_err(|_| PyTypeError::new_err(format!("via entry '{key}' must be a string")))
}

fn py_dict_to_json_object(input: Option<&Bound<'_, PyDict>>) -> PyResult<Value> {
    let mut values = serde_json::Map::new();
    let Some(input) = input else {
        return Ok(Value::Object(values));
    };

    for (key, value) in input {
        let key = key
            .extract::<String>()
            .map_err(|_| PyTypeError::new_err("query parameter keys must be strings"))?;
        values.insert(key, py_any_to_backend_json_value(&value)?);
    }

    Ok(Value::Object(values))
}

/// What a conversion does with one of Python's own typed values: a
/// `datetime`, `date`, `Decimal`, `UUID` or `bytes`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NativeValues {
    /// A workspace session: the value becomes the tagged typed value GRM
    /// stores, in the canonical form the core requires.
    Typed,
    /// A backend with no such values: they are refused. A `Decimal` is still
    /// read as the float it always was here.
    NotSupported,
}

/// A value of a workspace session request, which may hold Python's own typed
/// values at any depth (a batch carries its properties inside its operations).
fn py_any_to_json_value(value: &Bound<'_, PyAny>) -> PyResult<Value> {
    py_to_json_value(value, NativeValues::Typed)
}

/// A value for a backend that takes no native Python typed values.
fn py_any_to_backend_json_value(value: &Bound<'_, PyAny>) -> PyResult<Value> {
    py_to_json_value(value, NativeValues::NotSupported)
}

fn py_to_json_value(value: &Bound<'_, PyAny>, natives: NativeValues) -> PyResult<Value> {
    if value.is_none() {
        return Ok(Value::Null);
    }
    if let Ok(value) = value.extract::<bool>() {
        return Ok(Value::Bool(value));
    }
    if let Ok(value) = value.extract::<i64>() {
        return Ok(Value::from(value));
    }
    // A plain float or str is the common case and is never a typed value.
    let plain = value.is_exact_instance_of::<PyFloat>() || value.is_exact_instance_of::<PyString>();
    if !plain {
        match natives {
            NativeValues::Typed => {
                if let Some((kind, text)) = native_typed_text(value)? {
                    return canonical_typed_value(kind, &text);
                }
            }
            NativeValues::NotSupported => refuse_native_typed_value(value)?,
        }
    }
    if let Ok(value) = value.extract::<f64>() {
        return Ok(Value::from(value));
    }
    if let Ok(value) = value.extract::<String>() {
        return Ok(Value::String(value));
    }
    if let Ok(dict) = value.downcast::<PyDict>() {
        let mut values = serde_json::Map::new();
        for (key, value) in dict {
            let key = key
                .extract::<String>()
                .map_err(|_| PyTypeError::new_err("JSON object keys must be strings"))?;
            values.insert(key, py_to_json_value(&value, natives)?);
        }
        return Ok(Value::Object(values));
    }
    if let Ok(list) = value.downcast::<PyList>() {
        let mut values = Vec::with_capacity(list.len());
        for item in list {
            values.push(py_to_json_value(&item, natives)?);
        }
        return Ok(Value::Array(values));
    }
    Err(PyTypeError::new_err(match natives {
        NativeValues::Typed => {
            "graph values must be None, bool, int, float, str, datetime, date, Decimal, UUID, \
             bytes, dict, or list"
        }
        NativeValues::NotSupported => {
            "JSON values must be None, bool, int, float, string, dict, or list"
        }
    }))
}

/// The Python classes whose instances are typed values, looked up once.
struct NativeTypes {
    datetime: PyObject,
    date: PyObject,
    timedelta: PyObject,
    utc: PyObject,
    decimal: PyObject,
    uuid: PyObject,
}

static NATIVE_TYPES: GILOnceCell<NativeTypes> = GILOnceCell::new();

fn native_types(py: Python<'_>) -> PyResult<&'static NativeTypes> {
    NATIVE_TYPES.get_or_try_init(py, || {
        let datetime = py.import_bound("datetime")?;
        Ok(NativeTypes {
            datetime: datetime.getattr("datetime")?.unbind(),
            date: datetime.getattr("date")?.unbind(),
            timedelta: datetime.getattr("timedelta")?.unbind(),
            utc: datetime.getattr("timezone")?.getattr("utc")?.unbind(),
            decimal: py.import_bound("decimal")?.getattr("Decimal")?.unbind(),
            uuid: py.import_bound("uuid")?.getattr("UUID")?.unbind(),
        })
    })
}

/// Reads one of Python's own typed values as the GRM type it stands for and
/// the text of that value, or `None` when `value` is not one.
///
/// | Python | GRM | Text |
/// | --- | --- | --- |
/// | `datetime.datetime` with a UTC offset | `datetime` | the same instant in UTC |
/// | `datetime.date` | `date` | `YYYY-MM-DD` |
/// | `decimal.Decimal`, finite | `decimal` | plain digits, no exponent, no trailing zeros |
/// | `uuid.UUID` | `uuid` | lower-case hyphenated |
/// | `bytes` | `bytes` | standard base64 with padding |
///
/// Nothing is guessed. A datetime without a UTC offset names no instant, a NaN
/// or an infinite Decimal is no number, and a `timedelta` has no mapping here;
/// each is refused with a `TypeError` that says so. The text is not yet the
/// stored value: [`canonical_typed_value`] has the core parse it, so the
/// canonical form is the core's and not a second one written here.
fn native_typed_text(value: &Bound<'_, PyAny>) -> PyResult<Option<(PrimitiveKind, String)>> {
    let py = value.py();
    if let Ok(bytes) = value.downcast::<PyBytes>() {
        let encoded = py
            .import_bound("base64")?
            .call_method1("b64encode", (bytes,))?
            .call_method1("decode", ("ascii",))?
            .extract::<String>()?;
        return Ok(Some((PrimitiveKind::Bytes, encoded)));
    }
    let types = native_types(py)?;
    // A datetime is also a date, so it is looked for first.
    if value.is_instance(types.datetime.bind(py))? {
        if value.call_method0("utcoffset")?.is_none() {
            return Err(PyTypeError::new_err(
                "naive datetime values are not accepted: a datetime without a timezone names \
                 no instant, and GRM will not guess one. Give it a timezone first, for example \
                 value.replace(tzinfo=datetime.timezone.utc) if it is already in UTC, or \
                 value.astimezone() if it is in this machine's local time",
            ));
        }
        let text = value
            .call_method1("astimezone", (types.utc.bind(py),))?
            .call_method0("isoformat")?
            .extract::<String>()?;
        return Ok(Some((PrimitiveKind::DateTime, text)));
    }
    if value.is_instance(types.date.bind(py))? {
        let text = value.call_method0("isoformat")?.extract::<String>()?;
        return Ok(Some((PrimitiveKind::Date, text)));
    }
    if value.is_instance(types.decimal.bind(py))? {
        if !value.call_method0("is_finite")?.extract::<bool>()? {
            return Err(PyTypeError::new_err(
                "Decimal values must be finite: NaN and Infinity are not decimal values",
            ));
        }
        let plain = value
            .call_method1("__format__", ("f",))?
            .extract::<String>()?;
        return Ok(Some((PrimitiveKind::Decimal, plain_decimal_text(&plain))));
    }
    if value.is_instance(types.uuid.bind(py))? {
        return Ok(Some((
            PrimitiveKind::Uuid,
            value.str()?.extract::<String>()?,
        )));
    }
    if value.is_instance(types.timedelta.bind(py))? {
        return Err(PyTypeError::new_err(
            "timedelta values are not accepted: give a duration as its tagged value, for \
             example {\"$grm_type\": \"duration\", \"value\": \"PT1.5S\"}",
        ));
    }
    Ok(None)
}

/// Writes the fixed-point digits Python gives for a finite `Decimal` the one
/// way the core accepts a decimal: no trailing zeros after the point, no point
/// without digits after it, and no sign on zero. The number is unchanged;
/// `Decimal("7.50")` and `Decimal("7.5")` are the same decimal value.
fn plain_decimal_text(fixed: &str) -> String {
    let (negative, digits) = match fixed.strip_prefix('-') {
        Some(digits) => (true, digits),
        None => (false, fixed),
    };
    let digits = match digits.split_once('.') {
        Some((whole, fraction)) => {
            let fraction = fraction.trim_end_matches('0');
            if fraction.is_empty() {
                whole.to_string()
            } else {
                format!("{whole}.{fraction}")
            }
        }
        None => digits.to_string(),
    };
    let is_zero = digits.chars().all(|c| c == '0' || c == '.');
    if negative && !is_zero {
        format!("-{digits}")
    } else {
        digits
    }
}

/// The tagged typed value the core makes of `text`. The core is the only
/// judge of the canonical form, so text it will not take is refused here.
fn canonical_typed_value(kind: PrimitiveKind, text: &str) -> PyResult<Value> {
    grm_rs::parse_typed_value(kind, text).map_err(|error| {
        PyTypeError::new_err(format!(
            "cannot write this Python value as a GRM {}: {error} (got '{text}')",
            kind.keyword()
        ))
    })
}

/// The canonical text of a typed value, for the places that take a filter as
/// text and type it from the field.
fn canonical_typed_text(kind: PrimitiveKind, text: &str) -> PyResult<String> {
    let value = canonical_typed_value(kind, text)?;
    match value.get("value").and_then(Value::as_str) {
        Some(text) => Ok(text.to_string()),
        None => Err(PyRuntimeError::new_err("a typed value is missing its text")),
    }
}

/// Refuses Python's own typed values for a backend that has no mapping for
/// them. A `Decimal` is let through: this backend has always read it as a
/// float.
fn refuse_native_typed_value(value: &Bound<'_, PyAny>) -> PyResult<()> {
    let py = value.py();
    let types = native_types(py)?;
    let native = value.is_instance_of::<PyBytes>()
        || value.is_instance(types.date.bind(py))?
        || value.is_instance(types.uuid.bind(py))?
        || value.is_instance(types.timedelta.bind(py))?;
    if native {
        return Err(grm_err(grm_rs::GrmError::NotSupported(
            "Python datetime, date, UUID and bytes values are not supported by this backend",
        )));
    }
    Ok(())
}

fn python_value_to_string(value: &Bound<'_, PyAny>) -> PyResult<String> {
    if value.is_none() {
        return Err(PyTypeError::new_err(
            "None is not a supported graph value; omit the field instead",
        ));
    }
    if let Ok(value) = value.extract::<bool>() {
        return Ok(value.to_string());
    }
    if let Ok(value) = value.extract::<i64>() {
        return Ok(value.to_string());
    }
    if let Ok(value) = value.extract::<f64>() {
        return Ok(value.to_string());
    }
    if let Ok(value) = value.extract::<String>() {
        return Ok(value);
    }
    Err(PyTypeError::new_err(
        "graph values must be str, int, float, or bool",
    ))
}

fn runtime_node_model_to_py(py: Python<'_>, model: &RuntimeNodeModel) -> PyResult<PyObject> {
    let dict = PyDict::new_bound(py);
    dict.set_item("name", &model.name)?;
    dict.set_item("label", &model.label)?;
    dict.set_item("id_field", &model.id_field_name)?;
    dict.set_item("id_type", backend_id_type_name(model.id_type))?;
    let fields = PyList::empty_bound(py);
    for field in &model.fields {
        fields.append(runtime_field_to_py(py, field)?)?;
    }
    dict.set_item("fields", fields)?;
    Ok(dict.into())
}

fn runtime_rel_model_to_py(py: Python<'_>, model: &RuntimeRelModel) -> PyResult<PyObject> {
    let dict = PyDict::new_bound(py);
    dict.set_item("name", &model.name)?;
    dict.set_item("type", &model.rel_type)?;
    dict.set_item("from_model", &model.from_model)?;
    dict.set_item("to_model", &model.to_model)?;
    dict.set_item("id_field", &model.id_field_name)?;
    dict.set_item("id_type", backend_id_type_name(model.id_type))?;
    let fields = PyList::empty_bound(py);
    for field in &model.fields {
        fields.append(runtime_field_to_py(py, field)?)?;
    }
    dict.set_item("fields", fields)?;
    Ok(dict.into())
}

fn runtime_field_to_py(py: Python<'_>, field: &RuntimeField) -> PyResult<PyObject> {
    let dict = PyDict::new_bound(py);
    dict.set_item("name", &field.name)?;
    dict.set_item("type", field.value_type.keyword())?;
    dict.set_item("required", field.required)?;
    Ok(dict.into())
}

fn kernel_value_to_py(py: Python<'_>, value: &KernelValue) -> PyResult<PyObject> {
    match value {
        KernelValue::Scalar(value) => json_value_to_py(py, value),
        KernelValue::Node(node) => {
            let dict = PyDict::new_bound(py);
            dict.set_item("id", node.id)?;
            dict.set_item("labels", node.labels.clone())?;
            dict.set_item("props", json_object_to_py(py, &node.props)?)?;
            Ok(dict.into())
        }
        KernelValue::Rel(rel) => {
            let dict = PyDict::new_bound(py);
            dict.set_item("id", rel.id)?;
            dict.set_item("type", &rel.ty)?;
            dict.set_item("from", rel.from)?;
            dict.set_item("to", rel.to)?;
            dict.set_item("props", json_object_to_py(py, &rel.props)?)?;
            Ok(dict.into())
        }
    }
}

fn stored_node_to_py(py: Python<'_>, node: &StoredNode) -> PyResult<PyObject> {
    let dict = PyDict::new_bound(py);
    dict.set_item("id", node.id)?;
    dict.set_item("labels", node.labels.clone())?;
    dict.set_item("props", json_object_to_py(py, &node.props)?)?;
    Ok(dict.into())
}

fn stored_rel_to_py(py: Python<'_>, rel: &StoredRel) -> PyResult<PyObject> {
    let dict = PyDict::new_bound(py);
    dict.set_item("id", rel.id)?;
    dict.set_item("type", &rel.rel_type)?;
    dict.set_item("from", rel.from)?;
    dict.set_item("to", rel.to)?;
    dict.set_item("props", json_object_to_py(py, &rel.props)?)?;
    Ok(dict.into())
}

fn json_object_to_py(py: Python<'_>, object: &BTreeMap<String, Value>) -> PyResult<PyObject> {
    let dict = PyDict::new_bound(py);
    for (key, value) in object {
        dict.set_item(key, json_value_to_py(py, value)?)?;
    }
    Ok(dict.into())
}

fn json_value_to_py(py: Python<'_>, value: &Value) -> PyResult<PyObject> {
    match value {
        Value::Null => Ok(py.None()),
        Value::Bool(value) => Ok(value.into_py(py)),
        Value::Number(value) => {
            if let Some(value) = value.as_i64() {
                Ok(value.into_py(py))
            } else if let Some(value) = value.as_u64() {
                Ok(value.into_py(py))
            } else if let Some(value) = value.as_f64() {
                Ok(value.into_py(py))
            } else {
                Err(PyRuntimeError::new_err("unsupported numeric JSON value"))
            }
        }
        Value::String(value) => Ok(value.into_py(py)),
        Value::Array(values) => {
            let items = PyList::empty_bound(py);
            for value in values {
                items.append(json_value_to_py(py, value)?)?;
            }
            Ok(items.into())
        }
        Value::Object(values) => {
            let dict = PyDict::new_bound(py);
            for (key, value) in values {
                dict.set_item(key, json_value_to_py(py, value)?)?;
            }
            Ok(dict.into())
        }
    }
}

fn backend_id_type_name(id_type: BackendIdType) -> &'static str {
    match id_type {
        BackendIdType::Int64 => "int",
        BackendIdType::Uuid => "uuid",
    }
}

fn grm_err(err: grm_rs::GrmError) -> PyErr {
    PyGrmError::new_err(err.to_string())
}

#[pymodule]
fn _grm_rs(py: Python<'_>, module: &Bound<'_, PyModule>) -> PyResult<()> {
    module.add("GrmError", py.get_type_bound::<PyGrmError>())?;
    module.add_class::<PySession>()?;
    module.add_class::<PyServiceSession>()?;
    module.add_class::<PyNeo4jSession>()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio_stream::wrappers::TcpListenerStream;
    use tonic::transport::Server;

    #[test]
    fn a_decimal_is_written_the_one_way_the_core_accepts() {
        for (fixed, plain) in [
            ("7.50", "7.5"),
            ("7.5", "7.5"),
            ("1000", "1000"),
            ("1000.000", "1000"),
            ("-12.340", "-12.34"),
            ("0.00", "0"),
            ("-0", "0"),
            ("-0.00", "0"),
            ("0.000001", "0.000001"),
            ("-0.5", "-0.5"),
        ] {
            assert_eq!(plain_decimal_text(fixed), plain, "{fixed}");
            // The core takes that text as it is: nothing is left to normalise.
            let value = grm_rs::parse_typed_value(PrimitiveKind::Decimal, plain).unwrap();
            assert_eq!(value["value"], plain);
        }
    }

    #[test]
    fn a_backend_without_native_typed_values_refuses_them() {
        pyo3::prepare_freethreaded_python();
        Python::with_gil(|py| {
            let datetime = py.import_bound("datetime").unwrap();
            let utc = datetime
                .getattr("timezone")
                .unwrap()
                .getattr("utc")
                .unwrap();
            let natives = [
                datetime
                    .getattr("date")
                    .unwrap()
                    .call1((2026, 10, 8))
                    .unwrap(),
                datetime
                    .getattr("datetime")
                    .unwrap()
                    .call1((2026, 10, 8, 6, 58, 0, 0, utc))
                    .unwrap(),
                py.import_bound("uuid")
                    .unwrap()
                    .call_method0("uuid4")
                    .unwrap(),
                PyBytes::new_bound(py, b"grm").into_any(),
            ];
            for native in natives {
                let error = py_any_to_backend_json_value(&native).unwrap_err();
                assert!(
                    error.to_string().contains("not supported by this backend"),
                    "{error}"
                );
                // A workspace session takes the same value.
                assert!(py_any_to_json_value(&native).unwrap().is_object());
            }
            // Unchanged there: a Decimal is read as a float, as it always was.
            let decimal = py
                .import_bound("decimal")
                .unwrap()
                .getattr("Decimal")
                .unwrap()
                .call1(("7.50",))
                .unwrap();
            assert_eq!(py_any_to_backend_json_value(&decimal).unwrap(), json!(7.5));
            assert_eq!(
                py_any_to_json_value(&decimal).unwrap(),
                json!({"$grm_type": "decimal", "value": "7.5"})
            );
        });
    }

    #[test]
    fn service_session_routes_supported_python_surface_through_grpc() {
        pyo3::prepare_freethreaded_python();
        let temp = tempfile::tempdir().unwrap();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (addr, shutdown_tx, server) = runtime.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let service = grm_service_api::GrpcWorkspaceService::with_local_workspace_root(
                temp.path(),
                grm_service_api::ServiceSecurityConfig::anonymous_local(),
            )
            .into_server();
            let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel();
            let server = tokio::spawn(async move {
                Server::builder()
                    .add_service(service)
                    .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async {
                        let _ = shutdown_rx.await;
                    })
                    .await
            });
            (addr, shutdown_tx, server)
        });

        Python::with_gil(|py| {
            let mut session = PyServiceSession::new(
                py,
                &format!("http://{addr}"),
                "python-service-smoke",
                "create",
                "binary",
                None,
                None,
                None,
                None,
                0,
            )
            .unwrap();
            let field = PyDict::new_bound(py);
            field.set_item("name", "name").unwrap();
            field.set_item("type", "string").unwrap();
            field.set_item("required", true).unwrap();
            let fields = PyList::empty_bound(py);
            fields.append(field).unwrap();
            session
                .model_create(py, "User", "userId", fields.as_any())
                .unwrap();
            let values = PyDict::new_bound(py);
            values.set_item("name", "Ada").unwrap();
            let created = session
                .node_create(py, "User", Some(&values))
                .unwrap()
                .bind(py)
                .downcast::<PyDict>()
                .unwrap()
                .get_item("id")
                .unwrap()
                .unwrap()
                .extract::<i64>()
                .unwrap();
            let filters = PyDict::new_bound(py);
            filters.set_item("id", created).unwrap();
            let found = session
                .node_find(
                    py,
                    "User",
                    Some(&filters),
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                )
                .unwrap();
            assert_eq!(found.bind(py).downcast::<PyList>().unwrap().len(), 1);
        });

        assert!(temp.path().join("python-service-smoke.bin").exists());
        shutdown_tx.send(()).unwrap();
        runtime.block_on(async {
            server.await.unwrap().unwrap();
        });
    }
}
