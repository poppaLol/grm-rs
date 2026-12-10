# Flight-deck UI: build the Vite app, then serve it with nginx, which proxies
# /api to a grm-flight-deck-gateway container. Build from grm-flight-deck/:
#   docker build -t grm-flight-deck-ui:local grm-flight-deck
FROM node:22-slim AS build

WORKDIR /app

COPY package.json package-lock.json ./
RUN npm ci --no-audit --no-fund

COPY . .
RUN npm run build

FROM nginx:1.27-alpine AS runtime

# Rendered at start-up by the nginx image's envsubst step.
ENV GRM_FLIGHT_DECK_GATEWAY_UPSTREAM=http://flight-deck-gateway:3001

COPY docker/default.conf.template /etc/nginx/templates/default.conf.template
COPY --from=build /app/dist /usr/share/nginx/html

EXPOSE 8081
