# Tower light & buzzer wiring

A 12 V or 24 V industrial signal tower (red/green lamp + buzzer) is switched by
a relay board. **The Pi or Jetson never powers the lamp directly.**

```
 12/24V PSU (+) ──▶ relay COM (each channel)
 relay NO1 ──▶ tower RED      relay NO2 ──▶ tower GREEN      relay NO3 ──▶ BUZZER
 tower common wire ──▶ 12/24V PSU (–)
```

## Option 1: Raspberry Pi GPIO + 3/4-channel relay module (`driver: gpio`)
| Relay | Pi pin (BCM) | Header pin |
|---|---|---|
| IN1 (red) | GPIO17 | 11 |
| IN2 (green) | GPIO27 | 13 |
| IN3 (buzzer) | GPIO22 | 15 |
| VCC | 5V | 2 |
| GND | GND | 6 |

Most low-cost modules are active-low (`active_high: false`, the default in
`config/arivien.yml`). If the lamps are inverted, flip that setting.

## Option 2: LCUS USB relay (`driver: serial`)
Plug the board in (it appears as `/dev/ttyUSB0`) and map channels with
`relays: {red: 1, green: 2, buzzer: 3}`. This works on the Pi, the Jetson, or a laptop.

Press **Test tower** on the dashboard: red, then green, then buzzer, each
switches on in turn.
