# Releasing

One version covers everything that is published:

| Where | Package | From |
| --- | --- | --- |
| crates.io | `hitari-core` | `core/` |
| crates.io | `hitari-tracing`, which needs `hitari-core` | `tracing/` |
| crates.io | `hitari-opentelemetry`, which needs `hitari-tracing` | `opentelemetry/` |
| crates.io | `hitari-control`, with the tool `kubectl-hitari` | `control/` |
| PyPI | `hitari`, which has `hitari-core` built in | `python/` |
| ghcr.io | the image `hardbyte/hitari`, with the control service only | `control/Dockerfile` |
| ghcr.io | the Helm chart `hardbyte/charts/hitari`, which uses that image | `chart/` |
| GitHub releases | `kubectl-hitari` for Linux and macOS | `control/` |

The library for [Blood](blood/README.md) is not published anywhere. Others get it from the Git tag.

What is published stays: a version can be yanked, but not replaced or used again.

## A release

1. Set the version in the `Cargo.toml` of `core/`, `tracing/` (twice), `opentelemetry/` (twice),
   `control/` (twice) and `python/`, and in `chart/Chart.yaml` (twice). Set it in `blood/` too: in both `package.blood`, and in
   `hitari/follow.blood`. `cargo test` checks these. Run `cargo check` here and in `python/`, which updates both `Cargo.lock`.
   `hitari-tracing` and `hitari-control` need exactly this version of `hitari-core`, whose interface
   changes without notice.
2. Merge that to `main`. Run the tests, and the "Release" workflow by hand, which builds and checks
   everything but publishes nothing.
3. Tag that commit, and push the tag: `git tag v<version> && git push origin v<version>`. The same
   workflow then publishes, the GitHub release last. It can be run again: what is already out is skipped.
   If a crate isn't on crates.io yet, wait until only the approvals are left, then do steps 4 and 5 below,
   and then approve. They publish all crates of this version by hand, as the new one needs the others.

The workflow signs a record of the commit and the run that built the Python packages, the image and the
command line tool. To check it:

    gh attestation verify kubectl-hitari-x86_64-unknown-linux-musl.tar.gz --repo hardbyte/hitari
    gh attestation verify oci://ghcr.io/hardbyte/hitari:<version> --repo hardbyte/hitari

## Before the first release

No tokens are kept in this repository. Both registries trust the workflow `release.yml` instead.

1. The repository must be public, so that the links on both registries work.
2. On GitHub, make the environments `crates-io` and `pypi`, with yourself as the required reviewer, and
   only for tags that match `v*`. A tag then publishes nothing to either registry until you approve it.
3. On PyPI, add a [pending publisher](https://pypi.org/manage/account/publishing/) for the project
   `hitari`: owner `hardbyte`, repository `hitari`, workflow `release.yml`, environment `pypi`. This
   doesn't reserve the name.
4. crates.io only trusts a workflow for a crate that exists. So publish the first version by hand,
   from a clean checkout of the commit to tag, with a token that may publish new crates, and also
   new versions if some of the crates are out already:

       cargo publish -p hitari-core -p hitari-tracing -p hitari-opentelemetry -p hitari-control

5. In the settings of each of the crates, add a trusted publisher with the same values and the
   environment `crates-io`. Revoke the token.
6. Push the tag. The workflow skips the crates, as they are out, and publishes the rest.
7. GitHub keeps a new package private. So make the image and the chart public, each in its settings
   under [Packages](https://github.com/hardbyte?tab=packages). Then check it without a login:

       helm show chart oci://ghcr.io/hardbyte/charts/hitari
       docker logout ghcr.io && docker pull ghcr.io/hardbyte/hitari:<version>
