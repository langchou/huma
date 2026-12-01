# Huma Host — Self-hostable AI Coding Session Hub (Hono + Bun)
FROM oven/bun:1-alpine AS builder
WORKDIR /app

COPY package.json bun.lock tsconfig.base.json tsconfig.json ./
COPY packages ./packages
COPY scripts ./scripts

RUN bun install --frozen-lockfile --no-cache || bun install --no-cache
RUN bun build packages/cli/src/index.ts --outfile /app/dist/huma.js --target bun --format esm

FROM oven/bun:1-alpine AS runtime
WORKDIR /app

COPY --from=builder /app/dist/huma.js /app/huma.js

ENV HOST=0.0.0.0
ENV PORT=8787
ENV HUMA_DATA_DIR=/data

VOLUME ["/data"]
EXPOSE 8787

HEALTHCHECK --interval=30s --timeout=5s --start-period=5s --retries=3 \
  CMD wget -qO- http://127.0.0.1:8787/api/v1/health || exit 1

ENTRYPOINT ["bun", "/app/huma.js", "serve", "--host", "0.0.0.0", "--port", "8787", "--data-dir", "/data"]
