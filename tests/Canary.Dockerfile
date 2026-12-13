FROM oven/bun:1.3.12@sha256:8956c7667fa17beb6e3c664115e66bdacfe502da5d99603626e74c197bdef160 AS bun
FROM node:26-bookworm-slim@sha256:4a5807762790d6e489c993634938788d597859e636be4c5219f4f3690119ba2f
COPY --from=bun /usr/local/bin/bun /usr/local/bin/bun
WORKDIR /home/node
USER node
COPY canary-fetch.mjs ./
RUN node canary-fetch.mjs
COPY --from=routes commands.txt ./
COPY *.mjs canary-test.sh ./
CMD ["sh", "canary-test.sh"]
