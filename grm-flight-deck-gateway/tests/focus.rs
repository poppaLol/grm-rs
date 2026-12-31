//! The focus endpoint through the real gateway binary, against a service and a
//! workspace that belong only to this test.

use std::collections::{BTreeMap, BTreeSet};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use grm_rs::{
    DefineEdgeRequest, DefineNodeRequest, EdgeCreateRequest, FieldSpec, FieldValueType,
    NodeCreateRequest,
};
use grm_service_api::{
    GrpcWorkspaceClient, GrpcWorkspaceMode, GrpcWorkspaceService, ServiceSecurityConfig,
};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio_stream::wrappers::TcpListenerStream;

const SLICES: usize = 12;
const CRITERIA_PER_SLICE: usize = 2;
const SMALL_SLICES: usize = 2;

struct Gateway {
    process: Child,
    service: tokio::task::JoinHandle<()>,
    _workspace_root: tempfile::TempDir,
    client: reqwest::Client,
    url: String,
    roadmap: i64,
    other_roadmap: i64,
    small_roadmap: i64,
    product: i64,
    slices: Vec<i64>,
    decision: i64,
}

impl Drop for Gateway {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
        self.service.abort();
    }
}

async fn node(workspace: &mut GrpcWorkspaceClient, model: &str, title: &str) -> i64 {
    workspace
        .create_node(NodeCreateRequest {
            model: model.into(),
            props: BTreeMap::from([("title".into(), json!(title))]),
        })
        .await
        .unwrap()
        .id
}

async fn edge(workspace: &mut GrpcWorkspaceClient, model: &str, from: i64, to: i64) {
    workspace
        .create_edge(EdgeCreateRequest {
            model: model.into(),
            from,
            to,
            props: BTreeMap::new(),
        })
        .await
        .unwrap();
}

impl Gateway {
    /// Roadmap -HAS_SLICE-> Slice -HAS_CRITERION-> Criterion -HAS_NOTE-> Note
    /// -HAS_DEEP-> Deep, four links end to end, with one Decision that points
    /// at the first slice (so it is incoming to that slice). One Product owns
    /// that roadmap and two more: one with nothing under it, and a small one
    /// with two slices of its own.
    async fn start() -> Self {
        let workspace_root = tempfile::tempdir().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let service = GrpcWorkspaceService::with_local_workspace_root(
            workspace_root.path(),
            ServiceSecurityConfig::anonymous_local(),
        );
        let service = tokio::spawn(async move {
            tonic::transport::Server::builder()
                .add_service(service.into_server())
                .serve_with_incoming(TcpListenerStream::new(listener))
                .await
                .unwrap();
        });
        let mut workspace =
            GrpcWorkspaceClient::connect(&endpoint, "focus", GrpcWorkspaceMode::Create)
                .await
                .unwrap();
        for model in [
            "Product",
            "Roadmap",
            "Slice",
            "Criterion",
            "Note",
            "Deep",
            "Decision",
        ] {
            workspace
                .define_node(DefineNodeRequest {
                    name: model.into(),
                    id_field: format!("{}Id", model.to_lowercase()),
                    fields: vec![FieldSpec {
                        name: "title".into(),
                        value_type: FieldValueType::String,
                        required: true,
                    }],
                })
                .await
                .unwrap();
        }
        for (name, from, to) in [
            ("HAS_ROADMAP", "Product", "Roadmap"),
            ("HAS_SLICE", "Roadmap", "Slice"),
            ("HAS_CRITERION", "Slice", "Criterion"),
            ("HAS_NOTE", "Criterion", "Note"),
            ("HAS_DEEP", "Note", "Deep"),
            ("INFORMS_SLICE", "Decision", "Slice"),
        ] {
            workspace
                .define_edge(DefineEdgeRequest {
                    name: name.into(),
                    from_model: from.into(),
                    to_model: to.into(),
                    id_field: format!("{}Id", name.to_lowercase()),
                    fields: Vec::new(),
                })
                .await
                .unwrap();
        }

        let roadmap = node(&mut workspace, "Roadmap", "Focused roadmap").await;
        let other_roadmap = node(&mut workspace, "Roadmap", "Roadmap with nothing under it").await;
        let mut slices = Vec::new();
        for index in 0..SLICES {
            let slice = node(&mut workspace, "Slice", &format!("Slice {index}")).await;
            edge(&mut workspace, "HAS_SLICE", roadmap, slice).await;
            for criterion in 0..CRITERIA_PER_SLICE {
                let criterion = node(
                    &mut workspace,
                    "Criterion",
                    &format!("Criterion {index}.{criterion}"),
                )
                .await;
                edge(&mut workspace, "HAS_CRITERION", slice, criterion).await;
                if index == 0 {
                    let note = node(&mut workspace, "Note", "Note").await;
                    edge(&mut workspace, "HAS_NOTE", criterion, note).await;
                    let deep = node(&mut workspace, "Deep", "Four links out").await;
                    edge(&mut workspace, "HAS_DEEP", note, deep).await;
                }
            }
            slices.push(slice);
        }
        let decision = node(&mut workspace, "Decision", "Decision").await;
        edge(&mut workspace, "INFORMS_SLICE", decision, slices[0]).await;
        let small_roadmap = node(&mut workspace, "Roadmap", "Small roadmap").await;
        for index in 0..SMALL_SLICES {
            let slice = node(&mut workspace, "Slice", &format!("Small slice {index}")).await;
            edge(&mut workspace, "HAS_SLICE", small_roadmap, slice).await;
            for criterion in 0..CRITERIA_PER_SLICE {
                let criterion = node(
                    &mut workspace,
                    "Criterion",
                    &format!("Small criterion {index}.{criterion}"),
                )
                .await;
                edge(&mut workspace, "HAS_CRITERION", slice, criterion).await;
            }
        }
        let product = node(&mut workspace, "Product", "Product").await;
        for owned in [roadmap, other_roadmap, small_roadmap] {
            edge(&mut workspace, "HAS_ROADMAP", product, owned).await;
        }
        workspace.close().await.unwrap();

        let http_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let http_addr = http_listener.local_addr().unwrap();
        drop(http_listener);
        let process = Command::new(env!("CARGO_BIN_EXE_grm-flight-deck-gateway"))
            .env_clear()
            .env("GRM_SERVICE_ENDPOINT", endpoint)
            .env("GRM_FLIGHT_DECK_GATEWAY_BIND", http_addr.to_string())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let gateway = Self {
            process,
            service,
            _workspace_root: workspace_root,
            client: reqwest::Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(20))
                .build()
                .unwrap(),
            url: format!("http://{http_addr}/api/workspaces/focus"),
            roadmap,
            other_roadmap,
            small_roadmap,
            product,
            slices,
            decision,
        };
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if gateway
                    .client
                    .get(format!("{}/snapshot", gateway.url))
                    .send()
                    .await
                    .is_ok()
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("gateway did not start");
        gateway
    }

    async fn get(&self, query: &str) -> reqwest::Response {
        self.client
            .get(format!("{}/focus?{query}", self.url))
            .send()
            .await
            .unwrap()
    }

    async fn focus(&self, query: &str) -> Value {
        self.get(query)
            .await
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap()
    }
}

fn models(response: &Value) -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    for node in response["result"]["nodes"].as_array().unwrap() {
        *counts
            .entry(node["model"].as_str().unwrap().to_string())
            .or_default() += 1;
    }
    counts
}

fn counts(pairs: &[(&str, usize)]) -> BTreeMap<String, usize> {
    pairs
        .iter()
        .map(|(model, count)| (model.to_string(), *count))
        .collect()
}

#[tokio::test]
async fn focus_walks_outgoing_links_to_the_default_depth_whatever_the_snapshot_limit() {
    let gateway = Gateway::start().await;
    let response = gateway
        .focus(&format!("model=Roadmap&id={}", gateway.roadmap))
        .await;

    assert_eq!(response["depth"], 2);
    assert_eq!(response["maxDepth"], 3);
    assert_eq!(response["recordCap"], 500);
    assert_eq!(response["incoming"], false);
    assert_eq!(response["truncated"], false);
    assert_eq!(response["truncatedAtDepth"], Value::Null);
    assert_eq!(response["partialReason"], Value::Null);
    assert_eq!(response["omittedEdges"], 0);
    assert_eq!(
        response["result"]["summary"]["completeness"]["complete"],
        true
    );
    // The root, every slice and every criterion: nothing three links out, and
    // no decision, which only points in.
    assert_eq!(
        models(&response),
        counts(&[
            ("Criterion", SLICES * CRITERIA_PER_SLICE),
            ("Roadmap", 1),
            ("Slice", SLICES)
        ])
    );
    assert_eq!(
        response["result"]["edges"].as_array().unwrap().len(),
        SLICES + SLICES * CRITERIA_PER_SLICE
    );

    // Ids are strings, as everywhere in the gateway, and depths count links.
    let root_id = gateway.roadmap.to_string();
    assert_eq!(response["root"], json!({"id": root_id, "model": "Roadmap"}));
    assert_eq!(response["depths"][&root_id], 0);
    for node in response["result"]["nodes"].as_array().unwrap() {
        let id = node["id"].as_str().expect("node ids are strings");
        let expected = match node["model"].as_str().unwrap() {
            "Roadmap" => 0,
            "Slice" => 1,
            _ => 2,
        };
        assert_eq!(response["depths"][id], expected, "depth of {id}");
    }
    for edge in response["result"]["edges"].as_array().unwrap() {
        assert!(edge["id"].is_string() && edge["from"].is_string() && edge["to"].is_string());
    }
    // The schema travels with the result, so the view needs no snapshot.
    assert_eq!(
        response["result"]["schemaEdgeModels"]
            .as_array()
            .unwrap()
            .len(),
        6
    );

    // schema + summary + root; the root's only outgoing relationship, links
    // then records; then the slices' only outgoing relationship, links then
    // records, for all twelve slices at once. Fetching per record this was
    // 3 + 2 + 2 * SLICES = 29.
    assert_eq!(response["serviceCalls"], 7);

    // A snapshot bounded below the slice count loses slices; the focus does not.
    let snapshot: Value = gateway
        .client
        .get(format!("{}/snapshot?limit=5", gateway.url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let snapshot_slices = snapshot["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|node| node["model"] == "Slice")
        .count();
    assert_eq!(snapshot_slices, 5);
}

#[tokio::test]
async fn focus_depth_is_bounded_between_one_and_three() {
    let gateway = Gateway::start().await;
    let root = gateway.roadmap;

    let one = gateway
        .focus(&format!("model=Roadmap&id={root}&depth=1"))
        .await;
    assert_eq!(one["depth"], 1);
    assert_eq!(models(&one), counts(&[("Roadmap", 1), ("Slice", SLICES)]));

    let zero = gateway
        .focus(&format!("model=Roadmap&id={root}&depth=0"))
        .await;
    assert_eq!(zero["depth"], 1);

    // Asked for nine, given three: the notes three links out arrive, the
    // record four links out does not.
    let nine = gateway
        .focus(&format!("model=Roadmap&id={root}&depth=9"))
        .await;
    assert_eq!(nine["depth"], 3);
    assert_eq!(nine["truncated"], false);
    assert_eq!(
        models(&nine),
        counts(&[
            ("Criterion", SLICES * CRITERIA_PER_SLICE),
            ("Note", CRITERIA_PER_SLICE),
            ("Roadmap", 1),
            ("Slice", SLICES)
        ])
    );
    let deepest = nine["depths"]
        .as_object()
        .unwrap()
        .values()
        .map(|depth| depth.as_u64().unwrap())
        .max();
    assert_eq!(deepest, Some(3));
}

#[tokio::test]
async fn focus_says_when_the_record_cap_cut_the_result_short() {
    let gateway = Gateway::start().await;
    let root = gateway.roadmap;

    let capped = gateway
        .focus(&format!("model=Roadmap&id={root}&cap=4"))
        .await;
    assert_eq!(capped["recordCap"], 4);
    assert_eq!(capped["truncated"], true);
    assert_eq!(capped["truncatedAtDepth"], 1);
    assert_eq!(capped["result"]["nodes"].as_array().unwrap().len(), 4);
    assert_eq!(models(&capped), counts(&[("Roadmap", 1), ("Slice", 3)]));
    // Only links with both ends loaded are returned; the rest are counted.
    assert_eq!(capped["result"]["edges"].as_array().unwrap().len(), 3);
    assert_eq!(capped["omittedEdges"], SLICES - 3);
    // The three slices that were reached were never walked from.
    assert_eq!(capped["unexpandedRecords"], 3);
    let reason = capped["partialReason"].as_str().unwrap();
    assert!(reason.contains("cap of 4 records"), "{reason}");
    assert_eq!(capped["result"]["partialReason"], capped["partialReason"]);
    assert_eq!(
        capped["result"]["summary"]["completeness"]["complete"],
        false
    );

    // A cap reached two links out names that distance.
    let deeper = gateway
        .focus(&format!("model=Roadmap&id={root}&cap={}", SLICES + 2))
        .await;
    assert_eq!(deeper["truncated"], true);
    assert_eq!(deeper["truncatedAtDepth"], 2);
    assert_eq!(
        deeper["result"]["nodes"].as_array().unwrap().len(),
        SLICES + 2
    );

    // A cap that holds everything is not a truncation, and the cap itself is bounded.
    let exact = gateway
        .focus(&format!(
            "model=Roadmap&id={root}&cap={}",
            1 + SLICES + SLICES * CRITERIA_PER_SLICE
        ))
        .await;
    assert_eq!(exact["truncated"], false);
    let huge = gateway
        .focus(&format!("model=Roadmap&id={root}&cap=999999"))
        .await;
    assert_eq!(huge["recordCap"], 2_000);
    let none = gateway
        .focus(&format!("model=Roadmap&id={root}&cap=0"))
        .await;
    assert_eq!(none["recordCap"], 1);
    assert_eq!(none["truncated"], true);
    assert_eq!(none["result"]["nodes"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn focus_refuses_unknown_records_models_and_untyped_ids() {
    let gateway = Gateway::start().await;

    let missing = gateway.get("model=Roadmap&id=987654321").await;
    assert_eq!(missing.status(), reqwest::StatusCode::NOT_FOUND);
    assert_eq!(
        missing.text().await.unwrap(),
        "no Roadmap record with id 987654321"
    );

    // An id that exists, but under another model, is not that model's record.
    let wrong_model = gateway
        .get(&format!("model=Slice&id={}", gateway.roadmap))
        .await;
    assert_eq!(wrong_model.status(), reqwest::StatusCode::NOT_FOUND);

    let unknown_model = gateway.get("model=Nope&id=1").await;
    assert_eq!(unknown_model.status(), reqwest::StatusCode::BAD_REQUEST);
    assert_eq!(
        unknown_model.text().await.unwrap(),
        "unknown node model 'Nope'"
    );

    for id in ["abc", "1.5", "", "1%20OR%201=1"] {
        let untyped = gateway.get(&format!("model=Roadmap&id={id}")).await;
        assert_eq!(untyped.status(), reqwest::StatusCode::BAD_REQUEST, "{id}");
        assert_eq!(
            untyped.text().await.unwrap(),
            "focus id must be a whole number"
        );
    }
    let no_model = gateway.get("id=1").await;
    assert_eq!(no_model.status(), reqwest::StatusCode::BAD_REQUEST);

    // A record with nothing under it is a result, not an error.
    let alone = gateway
        .focus(&format!("model=Roadmap&id={}", gateway.other_roadmap))
        .await;
    assert_eq!(models(&alone), counts(&[("Roadmap", 1)]));
    assert_eq!(alone["truncated"], false);

    // The endpoint reads; it has no write form.
    let post = gateway
        .client
        .post(format!(
            "{}/focus?model=Roadmap&id={}",
            gateway.url, gateway.roadmap
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(post.status(), reqwest::StatusCode::METHOD_NOT_ALLOWED);
}

#[tokio::test]
async fn focus_walks_incoming_links_only_when_asked() {
    let gateway = Gateway::start().await;
    let root = gateway.roadmap;
    let decision = gateway.decision.to_string();
    let first_slice = gateway.slices[0].to_string();

    let outgoing = gateway.focus(&format!("model=Roadmap&id={root}")).await;
    assert!(
        !outgoing["depths"]
            .as_object()
            .unwrap()
            .contains_key(&decision)
    );

    // Roadmap -> Slice <- Decision: the decision is two links out once links
    // arriving at each record are walked too, and its link keeps its direction.
    let both = gateway
        .focus(&format!("model=Roadmap&id={root}&incoming=true"))
        .await;
    assert_eq!(both["incoming"], true);
    assert_eq!(both["truncated"], false);
    assert_eq!(both["depths"][&decision], 2);
    let informs = both["result"]["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|edge| edge["model"] == "INFORMS_SLICE")
        .collect::<Vec<_>>();
    assert_eq!(informs.len(), 1);
    assert_eq!(informs[0]["from"], decision);
    assert_eq!(informs[0]["to"], first_slice);
    // Walking back along the link that led to a record adds nothing twice.
    let ids = both["result"]["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|node| node["id"].as_str().unwrap())
        .collect::<BTreeSet<_>>();
    assert_eq!(ids.len(), both["result"]["nodes"].as_array().unwrap().len());
    // The decision, and the product that owns the roadmap.
    assert_eq!(ids.len(), 1 + SLICES + SLICES * CRITERIA_PER_SLICE + 2);

    // From the slice itself: its roadmap and its decision arrive, its criteria leave.
    let slice = gateway
        .focus(&format!(
            "model=Slice&id={first_slice}&depth=1&incoming=true"
        ))
        .await;
    assert_eq!(
        models(&slice),
        counts(&[
            ("Criterion", CRITERIA_PER_SLICE),
            ("Decision", 1),
            ("Roadmap", 1),
            ("Slice", 1)
        ])
    );
    let slice_out = gateway
        .focus(&format!("model=Slice&id={first_slice}&depth=1"))
        .await;
    assert_eq!(
        models(&slice_out),
        counts(&[("Criterion", CRITERIA_PER_SLICE), ("Slice", 1)])
    );
}

#[tokio::test]
async fn focus_does_not_walk_from_records_that_only_point_at_the_focus() {
    let gateway = Gateway::start().await;
    let root = gateway.roadmap;
    let product = gateway.product.to_string();

    // The product owns three roadmaps. It points at the focused one, so it is
    // shown, one link out; walking on from it would bring in its other
    // roadmaps and their slices, which have nothing to do with the focus.
    let focus = gateway
        .focus(&format!("model=Roadmap&id={root}&depth=3&incoming=true"))
        .await;
    assert_eq!(focus["truncated"], false);
    assert_eq!(focus["depths"][&product], 1);
    assert_eq!(
        models(&focus),
        counts(&[
            ("Criterion", SLICES * CRITERIA_PER_SLICE),
            ("Decision", 1),
            ("Note", CRITERIA_PER_SLICE),
            ("Product", 1),
            ("Roadmap", 1),
            ("Slice", SLICES)
        ])
    );
    for other in [gateway.other_roadmap, gateway.small_roadmap] {
        assert!(
            !focus["depths"]
                .as_object()
                .unwrap()
                .contains_key(&other.to_string()),
            "a sibling roadmap was reached through the product"
        );
    }
    // Only the link to the focused roadmap comes with the product.
    let owned = focus["result"]["edges"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|edge| edge["model"] == "HAS_ROADMAP")
        .count();
    assert_eq!(owned, 1);

    // The same from a slice: its roadmap and its decision are shown, and the
    // roadmap's other slices are not.
    let slice = gateway
        .focus(&format!(
            "model=Slice&id={}&depth=3&incoming=true",
            gateway.slices[0]
        ))
        .await;
    assert_eq!(
        models(&slice),
        counts(&[
            ("Criterion", CRITERIA_PER_SLICE),
            ("Decision", 1),
            ("Deep", CRITERIA_PER_SLICE),
            ("Note", CRITERIA_PER_SLICE),
            ("Roadmap", 1),
            ("Slice", 1)
        ])
    );

    // Walking down is unaffected: from the product, the roadmaps are
    // children, and their slices follow.
    let down = gateway
        .focus(&format!("model=Product&id={product}&depth=2&incoming=true"))
        .await;
    assert_eq!(
        models(&down),
        counts(&[
            ("Product", 1),
            ("Roadmap", 3),
            ("Slice", SLICES + SMALL_SLICES)
        ])
    );
}

#[tokio::test]
async fn focus_service_calls_follow_relationships_not_the_number_of_children() {
    let gateway = Gateway::start().await;

    // Twelve slices or two: the same relationships are read, once per level.
    let wide = gateway
        .focus(&format!("model=Roadmap&id={}", gateway.roadmap))
        .await;
    let narrow = gateway
        .focus(&format!("model=Roadmap&id={}", gateway.small_roadmap))
        .await;
    assert_eq!(
        models(&wide),
        counts(&[
            ("Criterion", SLICES * CRITERIA_PER_SLICE),
            ("Roadmap", 1),
            ("Slice", SLICES)
        ])
    );
    assert_eq!(
        models(&narrow),
        counts(&[
            ("Criterion", SMALL_SLICES * CRITERIA_PER_SLICE),
            ("Roadmap", 1),
            ("Slice", SMALL_SLICES)
        ])
    );
    assert_eq!(wide["serviceCalls"], 7);
    assert_eq!(narrow["serviceCalls"], wide["serviceCalls"]);

    // With arriving links read as well, each level adds one request per
    // relationship that touches its model, and one more where records are new:
    // root: HAS_SLICE (2), HAS_ROADMAP in (2); slices: HAS_CRITERION (2),
    // HAS_SLICE in (1, nothing new), INFORMS_SLICE in (2).
    let both = gateway
        .focus(&format!(
            "model=Roadmap&id={}&incoming=true",
            gateway.roadmap
        ))
        .await;
    assert_eq!(both["serviceCalls"], 3 + 4 + 5);
    let both_narrow = gateway
        .focus(&format!(
            "model=Roadmap&id={}&incoming=true",
            gateway.small_roadmap
        ))
        .await;
    // No decision informs the small roadmap's slices, so one request fewer.
    assert_eq!(both_narrow["serviceCalls"], 3 + 4 + 4);
}

// The summary endpoint is tested here because it needs the same service, gateway
// and workspace, and starting them is most of this file.
#[tokio::test]
async fn summary_answers_with_the_schema_and_the_counts_and_no_records() {
    let gateway = Gateway::start().await;
    let fetch = || async {
        gateway
            .client
            .get(format!("{}/summary", gateway.url))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .text()
            .await
            .unwrap()
    };
    let body = fetch().await;
    let summary: Value = serde_json::from_str(&body).unwrap();

    assert_eq!(summary["workspace"], "focus");
    assert_eq!(summary["backend"], "in-memory");
    let notes = CRITERIA_PER_SLICE;
    let slices = SLICES + SMALL_SLICES;
    let criteria = slices * CRITERIA_PER_SLICE;
    assert_eq!(
        summary["fullWorkspace"],
        json!({
            "nodeCount": 1 + 3 + slices + criteria + notes + notes + 1,
            "edgeCount": 3 + slices + criteria + notes + notes + 1,
            "nodeModelCount": 7,
            "edgeModelCount": 6,
            "nodeCounts": {
                "Criterion": criteria,
                "Decision": 1,
                "Deep": notes,
                "Note": notes,
                "Product": 1,
                "Roadmap": 3,
                "Slice": slices,
            },
            "edgeCounts": {
                "HAS_CRITERION": criteria,
                "HAS_DEEP": notes,
                "HAS_NOTE": notes,
                "HAS_ROADMAP": 3,
                "HAS_SLICE": slices,
                "INFORMS_SLICE": 1,
            },
        })
    );

    // The schema: each model's id field and fields, and each link model's ends.
    let slice = summary["schemaNodeModels"]
        .as_array()
        .unwrap()
        .iter()
        .find(|model| model["name"] == "Slice")
        .unwrap();
    assert_eq!(
        slice,
        &json!({
            "name": "Slice",
            "idField": "sliceId",
            "fields": [{"name": "title", "valueType": "string", "required": true}],
        })
    );
    let has_slice = summary["schemaEdgeModels"]
        .as_array()
        .unwrap()
        .iter()
        .find(|model| model["name"] == "HAS_SLICE")
        .unwrap();
    assert_eq!(has_slice["fromModel"], "Roadmap");
    assert_eq!(has_slice["toModel"], "Slice");
    assert_eq!(summary["nodeModels"].as_array().unwrap().len(), 7);
    assert_eq!(summary["edgeModels"].as_array().unwrap().len(), 6);
    assert_eq!(summary["schemaEdges"].as_array().unwrap().len(), 6);

    // Nothing in the answer is a record or a link, or could hold one.
    let keys = summary
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect::<BTreeSet<_>>();
    assert_eq!(
        keys,
        BTreeSet::from([
            "backend",
            "edgeModels",
            "fullWorkspace",
            "nodeModels",
            "schemaEdgeModels",
            "schemaEdges",
            "schemaNodeModels",
            "workspace",
        ])
    );

    // The same question gives the same bytes.
    assert_eq!(fetch().await, body);
}
