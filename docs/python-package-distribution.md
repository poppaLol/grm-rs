# Python Package Distribution

The Python package is published as an early public release for evaluation,
tutorials, and early application development. Early releases may change API or
backend capability details between versions.

## Package Names

- Distribution name: `grm-rs`
- Import name: `grm_rs`
- Published Python version: `0.4.0` (on PyPI since 2026-12-27)
- Previous Python version: `0.3.0`

Pip uses `==` for versions:

```bash
python -m pip install grm-rs==0.4.0
```

To install the latest available release without naming its version:

```bash
python -m pip install grm-rs
```

## Build A Local Wheel

From the repository root:

```bash
python -m pip install maturin
maturin build --manifest-path grm-python/Cargo.toml --release --out dist
```

Then install the wheel into a virtualenv:

```bash
python -m pip install ./dist/grm_rs-0.4.0-*.whl
```

## Alternative Distribution

During release development, packages can also be distributed as wheel files or
GitHub release assets:

1. Install a locally built wheel.
2. Download a wheel from a GitHub release.
3. Publish first to TestPyPI when validating release automation.

## GitHub Releases

Use the manual `Python Wheels` GitHub Actions workflow to build wheels. It can
either upload build artifacts only, or create/update a draft release such as:

```text
grm-python-v0.4.0
```

Users can install a downloaded wheel file:

```bash
python -m pip install ./grm_rs-0.4.0-*.whl
```

Or install directly from a release asset URL:

```bash
python -m pip install "https://github.com/<owner>/<repo>/releases/download/grm-python-v0.4.0/<wheel-file>.whl"
```

## PyPI Release Checks

Before publishing each release:

- build and verify wheels on each supported platform
- build and verify the source distribution
- confirm the Apache 2.0 license text is included
- install the candidate into a clean environment and run the Python smoke tests
- publish to TestPyPI first when changing release automation

## Trusted Publishing

The `Python Wheels` GitHub Actions workflow can publish verified artifacts to
PyPI without a stored API token. Run it manually from `main` with
`publish_pypi` enabled.

Configure the PyPI trusted publisher with:

- owner: `poppaLol`
- repository: `grm-rs`
- workflow: `python-wheels.yml`
- environment: `pypi`

The workflow requests GitHub's OIDC identity only in the publish job and uses
the `pypa/gh-action-pypi-publish` action to upload the distributions.

## Release 0.4.0

From 0.4.0 the Python package shares its version number with the Rust crates,
the Docker images and the Flight Deck. `CHANGELOG.md` at the repository root
lists what changed since 0.3.0, including the changes that can break existing
use: plain string filter values are now read as the field's declared type,
several query results are corrected, and the Neo4j backend returns fuller
values.

Typed primitive properties, including `datetime`, are written as tagged
values with an RFC3339 timestamp containing an explicit timezone:

```python
{"$grm_type": "datetime", "value": "2026-10-09T14:30:00Z"}
```

Native Python `datetime.datetime` objects are not converted automatically.

## Releasing A New Version

Merging a release PR publishes nothing. After it merges, run `Python Wheels`
from `main` with publishing disabled to inspect the artifacts. Each platform
installs its wheel and runs `tests/python_bindings_smoke.py` before artifacts
can be published. When ready, run from `main` with `publish_pypi=true` and,
optionally, `publish_release=true` with `release_tag` set to the release's
tag, such as `grm-python-v0.4.0`. The GitHub release is created as a draft;
publishing it, and publishing to PyPI, are separate explicit actions.
