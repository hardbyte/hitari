# The image that is released. It has only the control service, which release.yml builds without
# dependencies, once for each architecture. The Dockerfile one folder up is for tests and the demo.
FROM scratch
ARG TARGETARCH
ENV PATH=/usr/local/bin
COPY --chmod=755 $TARGETARCH/hitari-control /usr/local/bin/hitari-control
USER 65532:65532
ENTRYPOINT ["hitari-control"]
