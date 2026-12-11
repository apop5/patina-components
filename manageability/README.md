# Patina Manageability

`patina_manageability` is a `no_std`, early-DXE, boot-services-only manageability component.
Its current implementation provides IPMI over KCS, SMIC, BT, SSIF, and direct IPMB,
publishes a Rust `Ipmi` service, and optionally installs EDK II's `MdeModulePkg` `IPMI_PROTOCOL`.

This is not the distinct Intel `IpmiTransportProtocol` or an SMM provider. LAN, RMCP/RMCP+, serial/modem,
ACPI/SMBIOS discovery, and OS-facing ACPI/SMBIOS table generation are outside its scope.

## Platform integration

Implement `ManageabilityInfo` and explicitly register `ManageabilityComponent::<Platform>::new()` in the platform's component list.
Register `IpmiProtocolInstaller::new()` as well when C drivers need `IPMI_PROTOCOL`. Both components implement Patina's
`IntoComponent` trait. Configuration follows the platform-owned, opt-in model of Patina's `CpuInfo`; it requires
neither changes to DXE Core nor a PEI IPMI HOB.

Use Patina 24.6 or newer within the 24.x series for both the platform and this component. Patina 23 service and component
types are not interchangeable with Patina 24 types.

### DXE Core component registration

Add the component crate to the platform's dependencies (adjust the local path as needed):

```toml
[dependencies]
patina = { version = "24.6.0" }
patina_dxe_core = { version = "24.6.0" }
patina_manageability = { path = "../patina-components/manageability" }
```

In the platform binary, implement `ManageabilityInfo` as shown below, then register the provider and Rust consumers
in the platform's existing `ComponentInfo::components` implementation. The following wiring belongs in the platform
crate, which depends on `patina_dxe_core`:

```rust,ignore
use patina_dxe_core::{Add, Component, ComponentInfo};
use patina_manageability::{ManageabilityComponent, IpmiProtocolInstaller};

impl ComponentInfo for Platform {
    fn components(mut add: Add<Component>) {
        // Keep the platform's other components here too.
        add.component(ManageabilityComponent::<Platform>::new());
        add.component(DeviceIdConsumer);
        // Optional: only for existing C/UEFI IPMI clients.
        add.component(IpmiProtocolInstaller::new());
    }
}
```

`DeviceIdConsumer` is defined in the Rust command API example below. Rust consumers use the injected service directly;
they do not locate `IPMI_PROTOCOL`, construct an `IpmiService`, or register the service themselves. The provider publishes
the service only after discovery and ExitBootServices notification registration succeed. The dispatcher waits for
the provider's timer, event, and protocol service dependencies, and then for `Service<dyn Ipmi>` before running consumers.

### KCS example

```rust,no_run
extern crate alloc;
use alloc::{boxed::Box, vec};
use patina::component::IntoComponent;
use patina_manageability::{
    Error, Endpoint, ManageabilityComponent, ManageabilityConfig, ManageabilityInfo, IpmiProtocolInstaller, Timeouts,
    backend::{AccessWidth, AddressSpace, RegisterWindow},
};

struct Platform;

impl ManageabilityInfo for Platform {
    fn config() -> Result<ManageabilityConfig, Error> {
        // Example only: the platform must establish ownership and I/O decode.
        // SAFETY: On this example x64 platform, KCS owns ports 0xca2 and 0xca3,
        // byte accesses are supported, and no other agent accesses this window.
        let registers = unsafe {
            RegisterWindow::new(0xca2, 1, 2, AccessWidth::Byte, AddressSpace::IoPort)?
        };
        Ok(ManageabilityConfig {
            endpoints: vec![Endpoint::Kcs { id: "bmc-kcs", registers: Box::new(registers) }],
            preference: vec!["bmc-kcs"],
            timeouts: Timeouts::default(),
        })
    }
}

let provider = ManageabilityComponent::<Platform>::new().into_component();
let c_adapter = IpmiProtocolInstaller::new().into_component();
// Add provider and c_adapter to the platform's ComponentInfo::components list.
# let _ = (provider, c_adapter);
```

`ManageabilityInfo::config()` transfers ownership of endpoint resources and is called once when the registered component
dispatches. Register exactly one provider. Disable other DXE IPMI providers before enabling this component.
An existing Rust `Ipmi` service or `IPMI_PROTOCOL` causes initialization to fail before hardware probing. Platforms must also prevent
unadvertised access by other Rust components, SMM drivers, or other agents.

## EDK II PEI-to-DXE compatibility

Compatibility here means retaining EDK II ManageabilityPkg's PEI implementation and replacing its **DXE IPMI
provider**, not running this component as a PEIM or implementing every protocol in ManageabilityPkg.
The reference contracts were checked against edk2 commit
[`9816c5cd6d79895342b19886afc0160878b71f4c`](https://github.com/tianocore/edk2/tree/9816c5cd6d79895342b19886afc0160878b71f4c/ManageabilityPkg).

- The [IPMI PEIM](https://github.com/tianocore/edk2/blob/9816c5cd6d79895342b19886afc0160878b71f4c/ManageabilityPkg/Universal/IpmiProtocol/Pei/IpmiPpi.c)
  publishes `PEI_IPMI_PPI` (`a9731431-d968-4277-b752-a3a9a6ae1898`) for PEI callers.
  The [DXE provider](https://github.com/tianocore/edk2/blob/9816c5cd6d79895342b19886afc0160878b71f4c/ManageabilityPkg/Universal/IpmiProtocol/Dxe/IpmiProtocol.c)
  independently acquires and initializes its transport and publishes `IPMI_PROTOCOL`.
  There is no standard IPMI HOB or transport-session handoff between these providers. Patina likewise creates
  its own transport; it neither locates a PEI PPI in DXE nor dereferences PEI allocations or function pointers.
- Keep the IPMI PEIM and its PEI consumers enabled. Remove the competing DXE IPMI provider while retaining any
  desired DXE consumers of `IPMI_PROTOCOL`. In upstream's include, `PcdManageabilityDxeIpmiEnable` also gates
  `IpmiBlobTransferDxe`; preserve desired consumers explicitly rather than assuming they remain enabled.
  Keep PEI configuration and `ManageabilityInfo` sourced from the same platform hardware description.
- PEI transactions must finish before DXE takes exclusive ownership. Keep chipset decode and MMIO mappings valid.
  KCS initialization drains idle output or aborts a stale host transaction; it does not reset the BMC.
  SSIF requires PEI to consume its final response: there is no generic sequence-based way to distinguish a late
  PEI response from a new identical DXE request. Do not rely on discovery to make an unquiesced interface safe.
- BMC state survives the transition. In particular, a watchdog configured by `FrbPei` is not stopped or maintained
  automatically. The platform must budget discovery time and maintain or transition watchdog policy explicitly.
  The default initialization budget is five seconds **per candidate**, and every candidate is probed before
  publication; registration alone does not guarantee a watchdog deadline.
- Serial IPMI, MCTP, PLDM, and SMM/Standalone MM providers are not implemented here. Any retained SMM provider
  must use a separate interface or platform arbitration; duplicate-DXE detection cannot prevent SMM contention.

### Hardware configuration mapping

Upstream's common IPMI setup uses `PcdIpmiKcsIoBaseAddress` plus the IPMI register offsets for KCS, and
`PcdIpmiSsifSmbusSlaveAddr` for SSIF. These are platform configuration inputs, not values that DXE should discover
by scanning or by reading a PEI transport token.

`KcsRegisterWindow` supports the independent register roles in
`MANAGEABILITY_TRANSPORT_KCS_HARDWARE_INFO`, including platforms with different read/write addresses:

```rust,no_run
use patina_manageability::{
    Error,
    backend::{AccessWidth, AddressSpace, KcsRegisterWindow},
};

// Supply the same four addresses used by PEI, after establishing DXE ownership.
unsafe fn kcs_from_platform(
    data_in: usize, data_out: usize, command: usize, status: usize, memory_map: bool,
) -> Result<KcsRegisterWindow, Error> {
    let space = if memory_map { AddressSpace::Mmio } else { AddressSpace::IoPort };
    // SAFETY: The caller guarantees decoded/mapped, exclusively owned byte registers
    // that remain valid until ExitBootServices, and PEI has stopped accessing them.
    unsafe {
        KcsRegisterWindow::new([data_in, data_out, command, status], AccessWidth::Byte, space)
    }
}
```

Box this backend in `Endpoint::Kcs`. Data-in means host writes; data-out means host reads. Command is written
and status is read. `IoBaseAddress` is not used to override the explicit addresses. A regular `RegisterWindow`
remains sufficient when data-in/data-out and command/status share addresses. For MMIO the platform supplies
mapped addresses; `MemoryMap = TRUE` alone does not establish a mapping.

For SSIF, edk2's `BmcSlaveAddress` is decoded with `SMBUS_LIB_SLAVE_ADDRESS`, whereas `Endpoint::Ssif::address`
is already seven-bit. Apply `((bmc_slave_address >> 1) & 0x7f) as u8` before constructing the endpoint
(for example, edk2 `0x40` becomes `0x20`). Normal configuration validation then rejects reserved addresses.
The controller must be reacquired for DXE; the PEI SMBus PPI is not a usable DXE backend.

### Early-DXE dependency and publication order

| Dependency | Required availability and effect |
|------------|----------------------------------|
| Allocator | Must be initialized before dispatch: configuration, transports, and boot-lifetime services allocate memory. |
| `Service<dyn EventServices>` | Supplied by DXE Core; registers the ExitBootServices callback using Patina's closure-based event API. |
| `Service<dyn ProtocolServices>` | Supplied by DXE Core; checks for a competing IPMI provider without dereferencing its interface. The optional installer also uses it to publish the C protocol. |
| `Service<dyn ArchTimerFunctionality>` | Hard dependency of the provider, supplied through Patina storage. No EFI timer architectural protocol or `Stall` lookup is used. The timer must advance, have nonzero frequency, count upward, and expose range `0..=u64::MAX`; unsupported layouts fail explicitly. |
| KCS/BT/SMIC registers | Platform-owned, decoded I/O or mapped MMIO; no additional UEFI transport protocol is required by these backends. |
| SSIF/IPMB controller | A platform adapter must be ready when `ManageabilityInfo::config()` runs. A polling controller implementation can avoid DXE protocol dependencies; an adapter wrapping SMBus/I2C protocols cannot run before those providers exist. |
| Logger | Configure firmware logging before dispatch to retain initialization and per-endpoint diagnostics. |
| `IpmiProtocolInstaller` | Depends on `Service<dyn Ipmi>` and `Service<dyn ProtocolServices>`. It publishes the unchanged `IPMI_PROTOCOL` only after discovery succeeds. |

Register the provider and optional installer in the platform's early component list, before consumers. Patina
dependency injection still requires the core event, protocol, and architectural timer services; list order
does not bypass these prerequisites. Platform-only backend dependencies are not automatically tracked by the
provider's entry-point signature. If an adapter needs a later protocol, arrange its readiness before dispatch
or choose an early polling backend; acquisition errors must be returned, not hidden by fallback configuration.
The normal order is core allocator/event/protocol/timer readiness, platform hardware readiness, discovery and Rust
service publication, C protocol installation, then consumers. No runtime services, PCI enumeration, SMBIOS,
ACPI, or existing IPMI protocol is required for a directly configured KCS interface.

### Naming migration

The former `ipmi` directory and `patina_ipmi` crate are now `manageability` and `patina_manageability`.
Update Rust integration to `ManageabilityComponent`, `ManageabilityInfo`, and `ManageabilityConfig`.
The IPMI-specific Rust service, request/response API, and `IpmiProtocolInstaller` keep their names.
The C protocol GUID, calling convention, and layout are unchanged.

### Multiple KCS windows and non-adjacent registers

Each candidate window is a separate endpoint. Use `RegisterWindow::from_addresses` to provide the address of each
logical register independently, including descending or nonuniform mappings. For KCS the order is
`[data_address, status_command_address]`; no `data + 1` relationship is assumed.

```rust,no_run
extern crate alloc;
use alloc::{boxed::Box, vec, vec::Vec};
use patina_manageability::{
    Error, Endpoint, ManageabilityConfig, ManageabilityInfo, Timeouts,
    backend::{AccessWidth, AddressSpace, RegisterWindow},
};

struct MultiWindowPlatform;

impl ManageabilityInfo for MultiWindowPlatform {
    fn config() -> Result<ManageabilityConfig, Error> {
        let mut endpoints = Vec::new();
        for (id, data, status_command) in [
            ("kcs-0", 0xca2, 0xca3),
            ("kcs-1", 0xca4, 0xca5),
            ("kcs-2", 0xca6, 0xca7),
            ("kcs-3", 0xca8, 0xca1),
        ] {
            // SAFETY: On this example x64 platform, every listed register is
            // decoded, exclusively owned, and supports byte accesses.
            let registers = unsafe {
                RegisterWindow::from_addresses(
                    &[data, status_command], AccessWidth::Byte, AddressSpace::IoPort,
                )?
            };
            endpoints.push(Endpoint::Kcs { id, registers: Box::new(registers) });
        }
        Ok(ManageabilityConfig {
            endpoints,
            preference: vec!["kcs-0", "kcs-1", "kcs-2", "kcs-3"],
            timeouts: Timeouts::default(),
        })
    }
}
```

All four candidates are probed; the first available endpoint in `preference` is selected. This does not expose four
independent command services. Explicit register addresses also work for BT (`[control, data]`), SMIC
(`[data, status_control, flags]`), and MMIO. All registers in one `RegisterWindow` use the same address space and access
width; a custom `Registers` backend can handle mixed access rules.

### BT example

BT uses the same register-window backend as KCS, but logical register 0 is control and register 1 is the data buffer.
This example uses an illustrative x64 I/O base of `0xe4`; replace it with the platform's decoded, exclusively owned
BT register window. For MMIO, supply a mapped base, the appropriate spacing/access width, and `AddressSpace::Mmio`.

```rust,no_run
extern crate alloc;
use alloc::{boxed::Box, vec};
use patina::component::IntoComponent;
use patina_manageability::{
    Error, Endpoint, ManageabilityComponent, ManageabilityConfig, ManageabilityInfo, IpmiProtocolInstaller, Timeouts,
    backend::{AccessWidth, AddressSpace, RegisterWindow},
};

struct BtPlatform;

impl ManageabilityInfo for BtPlatform {
    fn config() -> Result<ManageabilityConfig, Error> {
        // SAFETY: On this example x64 platform, BT exclusively owns control
        // port 0xe4 and data port 0xe5, with byte accesses and I/O decode enabled.
        let registers = unsafe {
            RegisterWindow::new(0xe4, 1, 2, AccessWidth::Byte, AddressSpace::IoPort)?
        };
        Ok(ManageabilityConfig {
            endpoints: vec![Endpoint::Bt { id: "bmc-bt", registers: Box::new(registers) }],
            preference: vec!["bmc-bt"],
            timeouts: Timeouts::default(),
        })
    }
}

let provider = ManageabilityComponent::<BtPlatform>::new().into_component();
let c_adapter = IpmiProtocolInstaller::new().into_component();
// Add provider and c_adapter to the platform's ComponentInfo::components list.
# let _ = (provider, c_adapter);
```

### SSIF example

SSIF needs a platform SMBus controller adapter implementing `Smbus`, not a register window. The acquisition trait below
is an example integration contract: implement it for the platform's real adapter to initialize/acquire the controller
once and transfer its ownership. The crate does not supply a chipset-specific SMBus controller driver.

```rust,no_run
extern crate alloc;
use alloc::{boxed::Box, vec};
use core::marker::PhantomData;
use patina::component::IntoComponent;
use patina_manageability::{
    Error, Endpoint, ManageabilityComponent, ManageabilityConfig, ManageabilityInfo, IpmiProtocolInstaller, Timeouts,
    backend::Smbus,
};

trait PlatformSmbus: Smbus + Sized + 'static {
    fn acquire() -> Result<Self, Error>;
}

struct SsifPlatform<B>(PhantomData<B>);

impl<B: PlatformSmbus> ManageabilityInfo for SsifPlatform<B> {
    fn config() -> Result<ManageabilityConfig, Error> {
        let bus = B::acquire()?;
        Ok(ManageabilityConfig {
            endpoints: vec![Endpoint::Ssif {
                id: "bmc-ssif",
                bus: Box::new(bus),
                address: 0x20,
            }],
            preference: vec!["bmc-ssif"],
            timeouts: Timeouts::default(),
        })
    }
}

fn register_components<B: PlatformSmbus>() {
    let provider = ManageabilityComponent::<SsifPlatform<B>>::new().into_component();
    let c_adapter = IpmiProtocolInstaller::new().into_component();
    // Add provider and c_adapter to the platform's ComponentInfo::components list.
#   let _ = (provider, c_adapter);
}
```

Call the example registration function with the platform adapter type, or use those component expressions directly in
the platform's component list. Replace `0x20` with the BMC's **seven-bit** SMBus address, not an eight-bit address
containing the read/write bit. The adapter must honor transaction timeouts, handle SMBus block counts, and implement
PEC when requested; return acquisition and controller errors rather than silently substituting a different bus.

### Endpoint resources

| Interface | Backend and configuration |
|-----------|---------------------------|
| KCS | `Registers`: data at logical register 0, status/command at 1 |
| SMIC | `Registers`: data at 0, status/control at 1, flags at 2 |
| BT | `Registers`: control at 0, data buffer at 1 |
| SSIF | `Smbus` backend and seven-bit BMC address |
| Direct IPMB | `IpmbBus` backend and distinct seven-bit BMC and local addresses |

`RegisterWindow` supports x64 I/O ports and x64/AArch64 MMIO, register spacing, explicit per-register addresses,
and byte/word/dword accesses. Its unsafe constructors require exclusive access to valid, mapped registers with the
specified access semantics. Use a custom `Registers` implementation for platform-specific access rules.
This crate does not enable chipset decoding or map physical MMIO addresses.

SSIF and IPMB require platform controller adapters, not register-address guessing:

- `Smbus` implements SMBus block reads/writes, including count-byte handling and PEC when requested.
- `IpmbBus` sends requests as a master and receives responses addressed to the local slave address. It is not merely
  an I2C master write/read transaction or an IPMI `Send Message` bridge. Frames include the destination address byte.
- Each bus operation must complete within its supplied microsecond timeout and release any controller locks on return.
  Return `Error::NotReady` for an SSIF response that is not yet available, not a generic controller failure.
- Bus adapters must use polling or otherwise work at the caller's TPL; the service does not raise TPL while polling.
  Firmware callers must run on the BSP, at a TPL supported by their backend (normally application or callback).

## Discovery and selection

There is no universal IPMI command that discovers all host register addresses and buses. The platform supplies
trusted candidate endpoints. The component validates their configuration, initializes each interface, and probes it
with `Get Device ID`. It records availability and failure reasons for every candidate, including unselected ones.
Firmware-update mode is considered not ready.

Selection uses only `preference`, an explicit ordered list of endpoint IDs. An available endpoint that is not listed
cannot be selected. Duplicate IDs, unknown preferences, reserved bus addresses, and zero timeouts are configuration
errors. If no allowed endpoint is available, initialization fails and logs the endpoint-specific diagnostics.
No arbitrary I/O, MMIO, or bus-address scanning is performed.

BT buffer sizes and SSIF message sizes, multipart support, and PEC support are queried during initialization.
If a BMC explicitly reports that the capabilities command is unsupported, the transport logs this and uses the
32-byte baseline; other errors are not hidden. Direct IPMB is limited to 32-byte wire messages.

## Rust command API

Consumers request `Service<dyn Ipmi>` through Patina dependency injection:

```rust,no_run
use patina::{
    component::{component, service::Service},
    error::EfiError,
};
use patina_manageability::{Error, Ipmi, Request};

pub struct DeviceIdConsumer;

#[component]
impl DeviceIdConsumer {
    fn entry_point(self, ipmi: Service<dyn Ipmi>) -> Result<(), EfiError> {
        let mut payload = [0u8; 32];
        let response = ipmi.submit(
            Request { netfn: 0x06, lun: 0, command: 0x01, data: &[] },
            &mut payload,
        )?;
        if response.completion_code != 0 {
            log::error!("Get Device ID failed: {:#x}", response.completion_code);
            return Err(Error::Completion(response.completion_code).into());
        }
        log::info!("BMC device ID payload: {:02x?}", &payload[..response.data_len]);
        Ok(())
    }
}
```

NetFn is unshifted and must be even; LUN is 0 through 3. Responses separate the BMC completion code from the payload.
A nonzero completion code is not a transport failure. `BufferTooSmall` reports the required payload size, excluding
the completion code; the command has already executed. Do not blindly resubmit non-idempotent commands.

`endpoints()` returns the initial discovery report; `selected()` identifies the selected endpoint. These are discovery
snapshots, not continuously refreshed health reports.

## Reliability and lifecycle

- Commands are serialized across Rust and C callers. A concurrent or reentrant call returns `Busy`, not a spin wait.
- One deadline covers the complete transaction, not a fresh timeout per register or byte. Initialization has a separate
  deadline per candidate, shared by interface setup and the probe. An advancing monotonic clock and bounded controller
  backends are required. The component uses Patina's architectural timer; unsupported counter layouts fail explicitly.
- Fallback occurs only during discovery. Commands are never automatically replayed on another interface.
- An uncertain transaction failure faults the service: later submissions return `NotReady`. This prevents an
  unsequenced late response from being mistaken for the result of a later command. Recovery requires platform
  reinitialization (normally reboot); no automatic BMC reset is issued.
- KCS initialization can abort a stale host-interface transaction without resetting the BMC.
- An ExitBootServices callback stops submissions. Platforms must quiesce AP firmware activity before EBS; a bus operation
  already in progress must finish within its supplied timeout. This is not a runtime service.

## C compatibility

The optional adapter uses GUID `dbc6381f-5554-4d14-8ffd-76d787b8acbf`, the EFIAPI calling convention, and the
one-function-pointer layout from EDK II's `MdeModulePkg/Include/Protocol/IpmiProtocol.h`.
It uses LUN zero, includes the completion code as response byte zero, and reports required sizes in `UINT32` units
of bytes. Request/response buffer overlap is supported by staging; overwriting the protocol or size pointer is rejected.
As with other UEFI protocols, callers must supply valid memory; arbitrary invalid pointers cannot be made safe.

A zero-capacity response buffer reports a minimum requirement of one byte without executing the command. With a
nonzero undersized buffer, the command can execute and return the exact required size. This is not a side-effect-free
response-size query.

## Validation

```text
cargo test -p patina_manageability
cargo clippy -p patina_manageability --all-targets --all-features -- -D warnings
cargo check -p patina_manageability --target x86_64-unknown-uefi --features ci_features
cargo check -p patina_manageability --target aarch64-unknown-uefi --features ci_features
cargo fmt --all -- --check
```

Host tests verify Patina component dispatch, service dependency injection into a Rust consumer, and shutdown at
ExitBootServices. They also use scripted registers and bus backends to validate wire ordering, framing, discovery, selection, timeouts,
malformed data, checksums, and protocol-buffer behavior. They do not certify hardware interoperability. QEMU and
physical-platform validation, including platform SSIF/IPMB controller adapters, are required before production use.
