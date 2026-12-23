# The demo service. Build it from the root of the repository, which has the crate it needs:
#   docker build -f python/Dockerfile -t hitari-python:test .
FROM rust:1.98.1-bookworm AS build
COPY --from=ghcr.io/astral-sh/uv:0.11 /uv /usr/local/bin/
WORKDIR /src
COPY . .
RUN uv build --wheel --python 3.14 --out-dir /out python

FROM python:3.14-slim-bookworm
COPY --from=build /out/ /wheels/
RUN pip install --no-cache-dir /wheels/*.whl opentelemetry-sdk
COPY python/demo/ /demo/
CMD ["python", "/demo/quotes.py"]
