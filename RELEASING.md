# Releasing

One version covers everything that is published:

| Where | Package | From |
| --- | --- | --- |
| crates.io | `hitari-core` | `core/` |
| crates.io | `hitari-tracing`, which needs `hitari-core` | `tracing/` |
| crates.io | `hitari-control`, with the tool `kubectl-hitari` | `control/` |
| PyPI | `hitari`, which has `hitari-core` built in | `python/` |

What is published stays: a version can be yanked, but not replaced or used again.

## A release

1. Set the version in the `Cargo.toml` of `core/`, `tracing/` (twice), `control/` (twice) and `python/`, and
   in `chart/Chart.yaml` (twice). Run `cargo check` here and in `python/`, which updates both `Cargo.lock`.
   `hitari-tracing` and `hitari-control` need exactly this version of `hitari-core`, whose interface
   changes without notice.
2. Merge that to `main`. Run the tests, and the "Release" workflow by hand, which builds and checks
   everything but publishes nothing.
3. Tag that commit, and push the tag: `git tag v0.3.0 && git push origin v0.3.0`. The same workflow
   then publishes. It can be run again: what is already out is skipped.

## Before the first release

No tokens are kept in this repository. Both registries trust the workflow `release.yml` instead.

1. The repository must be public, so that the links on both registries work.
2. On GitHub, make the environments `crates-io` and `pypi`, with yourself as the required reviewer.
3. On PyPI, add a [pending publisher](https://pypi.org/manage/account/publishing/) for the project
   `hitari`: owner `hardbyte`, repository `hitari`, workflow `release.yml`, environment `pypi`. This
   doesn't reserve the name.
4. crates.io only trusts a workflow for a crate that exists. So publish the first version by hand,
   from a clean checkout of the commit to tag, with a token that may only publish new crates:

       cargo publish -p hitari-core -p hitari-tracing -p hitari-control

5. In the settings of each of the three crates, add a trusted publisher with the same values and the
   environment `crates-io`. Revoke the token.
6. Push the tag. The workflow skips the crates, as they are out, and publishes to PyPI.
