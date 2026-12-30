# The demo service. Build it from this directory:
#   docker build -t hitari-blood:test blood
FROM debian:trixie-slim AS build
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates clang curl git lld
ARG BLOOD=0.0.28
RUN curl -fsSL https://raw.githubusercontent.com/anomalyco/blood/v$BLOOD/tools/install/install.sh \
    | sh -s -- --version $BLOOD
WORKDIR /src
COPY . .
# Not for the processor of the machine that builds it, as is usual.
RUN BLOOD_CPU=generic ~/.blood/bin/blood build reviews.main --release -o /reviews

FROM debian:trixie-slim
COPY --from=build /reviews /usr/local/bin/
CMD ["reviews"]
