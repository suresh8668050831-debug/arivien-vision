# WhatsApp alerts (Meta WhatsApp Business Cloud API)

1. Create a Meta app with the WhatsApp product (developers.facebook.com) and
   add a business phone number. Note the **Phone number ID**.
2. Create a **System User permanent token** with `whatsapp_business_messaging`.
3. Create and get approval for a *Utility* template named `arivien_alert`, with
   a body that takes 3 parameters, e.g.:
   `Arivien alert: {{1}}. {{2}}. Started {{3}}.`
4. Fill `.env`: `WHATSAPP_PHONE_NUMBER_ID`, `WHATSAPP_TOKEN`, `WHATSAPP_TO`
   (country code + number, no `+`, e.g. `919876543210`).

`mode: template` always delivers. `mode: text` sends the camera snapshot with a
caption, but WhatsApp only delivers it if the recipient has messaged the
business number in the last 24 hours.

Sending WhatsApp alerts means snapshots and alert text leave the site. For
Option A ("zero data egress") customers, leave WhatsApp off and use the tower
light, or a self-hosted ntfy server on the LAN.
