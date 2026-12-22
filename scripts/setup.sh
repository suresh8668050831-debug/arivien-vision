#!/usr/bin/env bash
# First-time setup on the box: creates .env and the MQTT password file.
set -euo pipefail
cd "$(dirname "$0")/.."

if [ ! -f .env ]; then
  cp .env.example .env
  pw=$(head -c 18 /dev/urandom | base64 | tr -d '/+=')
  sed -i "s/^MQTT_PASSWORD=.*/MQTT_PASSWORD=$pw/; s/^FRIGATE_MQTT_PASSWORD=.*/FRIGATE_MQTT_PASSWORD=$pw/" .env
  echo "Created .env with a random MQTT password. Fill in camera and notification settings."
fi

# Dashboard password: without one, anyone on the shop Wi-Fi can silence alarms.
if grep -q '^DASHBOARD_PASSWORD=$' .env; then
  dpw=$(head -c 12 /dev/urandom | base64 | tr -d '/+=')
  sed -i "s/^DASHBOARD_PASSWORD=$/DASHBOARD_PASSWORD=$dpw/" .env
  echo
  echo "Dashboard login (write it down; it is shown only once):"
  echo "  user: admin   password: $dpw"
  echo
fi

set -a; . ./.env; set +a
docker run --rm -v "$PWD/config/mosquitto:/mosquitto/config" eclipse-mosquitto:2 \
  sh -c "touch /mosquitto/config/passwd && chmod 0700 /mosquitto/config/passwd && \
         mosquitto_passwd -b /mosquitto/config/passwd '$MQTT_USER' '$MQTT_PASSWORD'"
echo "MQTT user '$MQTT_USER' written to config/mosquitto/passwd."
