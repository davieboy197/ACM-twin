# Example: route a private task past a stronger stranger

## The question

A coding agent has a private task — "summarise my notes" —
and three devices: a 64-core stranger it has never paired
with, a paired laptop, and a paired desktop. Where may the
task go?

## With the CLI

`task.json`:

```json
{"id": "t1", "sensitivity": "Private", "payload": "summarise my notes"}
```

`devices.json`:

```json
[
  {"id": "stranger", "trust": "Untrusted", "cpu_cores": 64, "ram_gb": 128.0, "has_npu": true, "plugged_in": true, "battery_percent": null},
  {"id": "laptop", "trust": "Paired", "cpu_cores": 8, "ram_gb": 16.0, "has_npu": false, "plugged_in": true, "battery_percent": null},
  {"id": "desktop", "trust": "PairedWithEnclave", "cpu_cores": 16, "ram_gb": 32.0, "has_npu": true, "plugged_in": true, "battery_percent": null}
]
```

```sh
twin route task.json devices.json
# chosen: desktop
```

The stranger has 64 cores and is never chosen. The desktop
wins among the paired devices because it has the highest
routing score (cores + half the RAM + 4 for an NPU).

Now remove the paired devices, leaving only the stranger:

```sh
twin route task.json devices-stranger-only.json
# refused: no eligible device
# (exit code 1)
```

A refusal is an answer, not a crash. The task is held, the
prompt is never sent.

## With the Rust API

```rust
use acm_core::{route_task, Capability, DeviceId, KnownDevice, Task, TrustLevel};
use acm_core::task::Sensitivity;

fn dev(name: &str, cores: u32, trust: TrustLevel) -> KnownDevice {
    KnownDevice {
        id: DeviceId(name.into()),
        trust,
        capability: Capability {
            device_name: name.into(),
            cpu_cores: cores,
            ram_gb: 16.0,
            has_npu: false,
            battery_percent: None,
            plugged_in: true,
        },
    }
}

let devices = vec![
    dev("stranger", 64, TrustLevel::Untrusted),
    dev("laptop", 8, TrustLevel::Paired),
    dev("desktop", 16, TrustLevel::PairedWithEnclave),
];
let task = Task {
    id: "t1".into(),
    sensitivity: Sensitivity::Private,
    payload: "summarise my notes".into(),
};
let chosen = route_task(&task, &devices).unwrap();
assert_ne!(chosen.id.0, "stranger");

// A public task may use the stranger — that is the difference
// between Public and Private, and the agent must not mix them up.
let public = Task { sensitivity: Sensitivity::Public, ..task.clone() };
let chosen = route_task(&public, &devices).unwrap();
assert_eq!(chosen.id.0, "stranger");
```

## The rule behind it

Private means "only paired devices are eligible", and the
router picks the highest routing score among the eligible
ones. The agent never re-implements this: it calls
`route_task` (or `twin route`) and accepts the refusal.
