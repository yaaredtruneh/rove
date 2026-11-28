//! The labeled demo home stays consistent with its query suite.

use std::path::Path;

#[test]
fn every_labeled_file_exists_in_the_demo_home() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata");
    let suite: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.join("demo-home.queries.json")).unwrap())
            .unwrap();
    let corpus = root.join(suite["corpus"].as_str().unwrap());
    let queries = suite["queries"].as_array().unwrap();
    assert!(queries.len() >= 50);
    for q in queries {
        let expected = q["expected"].as_array().unwrap();
        assert!(!expected.is_empty(), "{q}");
        for e in expected {
            let path = corpus.join(e.as_str().unwrap());
            assert!(
                path.exists(),
                "missing {} for {}",
                path.display(),
                q["query"]
            );
        }
    }
}
