# Manageability

The `patina_manageability` crate provides platform-configured KCS, SMIC, BT, SSIF, and direct IPMB access in early DXE.
It publishes a Rust service and an optional EDK II-compatible `IPMI_PROTOCOL`.

Platforms implement `ManageabilityInfo`, supplying candidate endpoints and an ordered selection preference, and register
`ManageabilityComponent`. Register `IpmiProtocolInstaller` when C drivers also need access.

EDK II ManageabilityPkg's IPMI PEIM can continue to publish `PEI_IPMI_PPI` for PEI consumers.
Patina initializes its own DXE transport using matching platform hardware configuration; upstream does not define
an IPMI HOB handoff. PEI PPIs and transport tokens must not be reused in DXE.
`KcsRegisterWindow` supports the four independent data-in, data-out, command, and status addresses in edk2's KCS
hardware information. SSIF requires conversion of edk2's encoded SMBus address to a seven-bit address.

Early dispatch requires an initialized allocator, Patina boot services, and `Service<dyn ArchTimerFunctionality>`.
KCS needs no other UEFI protocol. SSIF/IPMB additionally require a platform controller adapter available at dispatch;
an adapter relying on a DXE SMBus/I2C protocol delays availability until that protocol is installed.
The optional installer publishes `IPMI_PROTOCOL` only after the Rust service is ready. Registering components first
does not bypass dependency injection or make a missing timer/controller available.

Finish PEI transactions, preserve I/O decode/MMIO mappings, and disable competing DXE providers before takeover.
Initialization does not reset the BMC or stop a PEI-configured FRB2 watchdog. Budget discovery against that watchdog
and provide platform-owned watchdog maintenance or policy transition.

See the crate-level documentation for the PEI-to-DXE contract, configuration examples, hardware-backend contracts, discovery and fallback
behavior, API details, lifecycle requirements, and validation commands. SSIF/IPMB require platform bus-controller
adapters. Scripted host tests are not a substitute for QEMU and physical-platform testing.
