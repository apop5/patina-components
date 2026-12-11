//! Patina component registration, timer adaptation, and protocol publication.

use crate::{
    Error, Ipmi,
    backend::Clock,
    config::ManageabilityInfo,
    protocol::{IPMI_PROTOCOL_GUID, ProtocolWrapper},
    service::IpmiService,
};
use alloc::boxed::Box;
use core::marker::PhantomData;
use patina::{
    component::{
        Storage, component,
        service::{
            Service,
            perf_timer::ArchTimerFunctionality,
            uefi_services::{
                event::{EventServices, EventServicesExt},
                protocol::{ProtocolError, ProtocolServices, ProtocolServicesExt},
                tpl::Tpl,
            },
        },
    },
    error::EfiError,
    standard::efi,
};

/// Early-DXE provider; requires an allocator and Patina timer, event, and protocol services.
pub struct ManageabilityComponent<P: ManageabilityInfo>(PhantomData<P>);

impl<P: ManageabilityInfo> Default for ManageabilityComponent<P> {
    fn default() -> Self {
        Self::new()
    }
}

impl<P: ManageabilityInfo> ManageabilityComponent<P> {
    pub const fn new() -> Self {
        Self(PhantomData)
    }
}

struct ArchClock {
    timer: Service<dyn ArchTimerFunctionality>,
    origin: u64,
    frequency: u64,
}

impl ArchClock {
    fn new(timer: Service<dyn ArchTimerFunctionality>) -> Result<Self, Error> {
        let frequency = timer.perf_frequency();
        // The timer service exposes arbitrary counter ranges. Refuse unsupported
        // counters rather than turn a downward-counting clock into false deadlines.
        if frequency == 0 || timer.cpu_count_start() != 0 || timer.cpu_count_end() != u64::MAX {
            return Err(Error::Unsupported);
        }
        let origin = timer.cpu_count();
        Ok(Self { timer, origin, frequency })
    }
}

impl Clock for ArchClock {
    fn now_us(&self) -> u64 {
        let ticks = self.timer.cpu_count().wrapping_sub(self.origin);
        ((u128::from(ticks) * 1_000_000) / u128::from(self.frequency)) as u64
    }
}

fn ensure_no_provider(protocols: &dyn ProtocolServices) -> Result<(), EfiError> {
    match protocols.locate_interface(IPMI_PROTOCOL_GUID) {
        Ok(_) => Err(EfiError::AlreadyStarted),
        Err(ProtocolError::NotFound) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

#[component]
impl<P: ManageabilityInfo> ManageabilityComponent<P> {
    fn entry_point(
        self,
        timer: Service<dyn ArchTimerFunctionality>,
        events: Service<dyn EventServices>,
        protocols: Service<dyn ProtocolServices>,
        storage: &mut Storage,
    ) -> Result<(), EfiError> {
        let result = (|| {
            if storage.get_service::<dyn Ipmi>().is_some() {
                return Err(EfiError::AlreadyStarted);
            }
            ensure_no_provider(*protocols)?;
            let config = P::config()?;
            let clock = ArchClock::new(timer)?;
            let service = Box::new(IpmiService::discover(config, Box::new(clock))?);
            // Callback and Rust service share a boot-lifetime allocation.
            let service: &'static IpmiService = Box::leak(service);
            register_exit(*events, service)?;
            storage.add_service(service);
            Ok(())
        })();
        result.inspect_err(|error| log::error!("Manageability component initialization failed: {error:?}"))
    }
}

/// Optional C compatibility adapter; Rust components consume `Service<dyn Ipmi>`.
#[derive(Default)]
pub struct IpmiProtocolInstaller;

#[component]
impl IpmiProtocolInstaller {
    pub const fn new() -> Self {
        Self
    }

    fn entry_point(self, service: Service<dyn Ipmi>, protocols: Service<dyn ProtocolServices>) -> Result<(), EfiError> {
        let result = (|| {
            ensure_no_provider(*protocols)?;
            protocols.install_protocol(None, ProtocolWrapper::new(service))?;
            Ok(())
        })();
        result.inspect_err(|error| log::error!("IPMI protocol installation failed: {error:?}"))
    }
}

fn register_exit(events: &dyn EventServices, service: &'static IpmiService) -> Result<(), EfiError> {
    if let Err(error) =
        events.on_event_group_self_managed(efi::EVENT_GROUP_EXIT_BOOT_SERVICES.into(), Tpl::Notify, move |_| {
            service.stop()
        })
    {
        service.stop();
        return Err(error.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::rc::Rc;
    use core::{
        cell::{Cell, RefCell},
        sync::atomic::{AtomicU64, Ordering},
    };
    use patina::component::service::perf_timer::MockArchTimerFunctionality;
    use patina::component::service::uefi_services::{
        event::{Event, EventError, MockEventServices},
        protocol::{MockProtocolServices, ProtocolPtr},
    };
    use patina::component::{IntoComponent, service::IntoService};

    #[test]
    fn duplicate_provider_is_rejected_without_dereferencing_it() {
        let mut protocols = MockProtocolServices::new();
        protocols.expect_locate_interface().once().returning(|guid| {
            assert_eq!(guid, IPMI_PROTOCOL_GUID);
            Ok(ProtocolPtr::from_raw(core::ptr::dangling_mut()).unwrap())
        });
        assert_eq!(ensure_no_provider(&protocols), Err(EfiError::AlreadyStarted));
    }

    #[test]
    fn only_not_found_is_accepted_as_absence() {
        for (status, expected) in
            [(ProtocolError::NotFound, Ok(())), (ProtocolError::DeviceError, Err(EfiError::DeviceError))]
        {
            let mut protocols = MockProtocolServices::new();
            protocols.expect_locate_interface().once().returning(move |_| Err(status));
            assert_eq!(ensure_no_provider(&protocols), expected);
        }
    }

    #[test]
    fn clock_validates_frequency_and_preserves_microseconds() {
        let mut timer = MockArchTimerFunctionality::new();
        timer.expect_perf_frequency().return_const(1_000_000u64);
        timer.expect_cpu_count_start().return_const(0u64);
        timer.expect_cpu_count_end().return_const(u64::MAX);
        timer.expect_cpu_count().times(1).return_const(42u64);
        let clock = ArchClock::new(Service::mock(Box::new(timer))).unwrap();
        assert_eq!(clock.frequency, 1_000_000);
        assert_eq!(clock.origin, 42);
    }

    #[test]
    fn zero_frequency_is_an_explicit_initialization_error() {
        let mut timer = MockArchTimerFunctionality::new();
        timer.expect_perf_frequency().return_const(0u64);
        assert!(matches!(ArchClock::new(Service::mock(Box::new(timer))), Err(Error::Unsupported)));
    }

    #[test]
    fn duplicate_rust_service_is_rejected_before_platform_resources_are_acquired() {
        struct Platform;
        impl ManageabilityInfo for Platform {
            fn config() -> Result<crate::ManageabilityConfig, Error> {
                panic!("duplicate provider must not acquire platform resources");
            }
        }
        let mut storage = Storage::new();
        storage.add_service(crate::service::tests::service().0);
        let result = ManageabilityComponent::<Platform>::new().entry_point(
            Service::mock(Box::new(MockArchTimerFunctionality::new())),
            Service::mock(Box::new(MockEventServices::new())),
            Service::mock(Box::new(MockProtocolServices::new())),
            &mut storage,
        );
        assert_eq!(result, Err(EfiError::AlreadyStarted));
    }

    #[test]
    fn exit_boot_services_callback_stops_command_submission() {
        let service = Box::leak(Box::new(crate::service::tests::service().0));
        let mut events = MockEventServices::new();
        events.expect_create_event_for_group().once().returning(|guid, tpl, mut callback| {
            assert_eq!(tpl, Tpl::Notify);
            assert_eq!(guid, efi::EVENT_GROUP_EXIT_BOOT_SERVICES);
            let event = Event::from_raw(core::ptr::dangling_mut()).unwrap();
            callback(event);
            Ok(event)
        });
        register_exit(&events, service).unwrap();
        assert_eq!(
            service.submit(crate::Request { netfn: 6, lun: 0, command: 1, data: &[] }, &mut []),
            Err(Error::Stopped)
        );
    }

    #[test]
    fn failed_event_registration_stops_the_unpublished_service() {
        let service = Box::leak(Box::new(crate::service::tests::service().0));
        let mut events = MockEventServices::new();
        events.expect_create_event_for_group().once().returning(|_, _, _| Err(EventError::Internal));
        assert_eq!(register_exit(&events, service), Err(EfiError::Unsupported));
        assert_eq!(
            service.submit(crate::Request { netfn: 6, lun: 0, command: 1, data: &[] }, &mut []),
            Err(Error::Stopped)
        );
    }

    struct Platform;

    impl ManageabilityInfo for Platform {
        fn config() -> Result<crate::ManageabilityConfig, Error> {
            Ok(crate::service::tests::platform_config())
        }
    }

    struct TestService<T: ?Sized>(Box<T>);

    impl<T: ?Sized + 'static> IntoService for TestService<T> {
        fn register(self, storage: &mut Storage) {
            let service: &'static T = Box::leak(self.0);
            Self::register_service::<T>(storage, Box::leak(Box::new(service)));
        }
    }

    fn add_platform_services(storage: &mut Storage, events: MockEventServices) {
        let mut timer = MockArchTimerFunctionality::new();
        timer.expect_perf_frequency().once().return_const(1_000_000u64);
        timer.expect_cpu_count_start().once().return_const(0u64);
        timer.expect_cpu_count_end().once().return_const(u64::MAX);
        let ticks = AtomicU64::new(0);
        timer.expect_cpu_count().returning(move || ticks.fetch_add(1, Ordering::Relaxed));
        storage.add_service(TestService::<dyn ArchTimerFunctionality>(Box::new(timer)));
        storage.add_service(TestService::<dyn EventServices>(Box::new(events)));
        let mut protocols = MockProtocolServices::new();
        protocols.expect_locate_interface().once().returning(|guid| {
            assert_eq!(guid, IPMI_PROTOCOL_GUID);
            Err(ProtocolError::NotFound)
        });
        storage.add_service(TestService::<dyn ProtocolServices>(Box::new(protocols)));
    }

    struct Consumer(Rc<Cell<bool>>);

    #[component]
    impl Consumer {
        fn entry_point(self, ipmi: Service<dyn Ipmi>) -> Result<(), EfiError> {
            assert_eq!(ipmi.selected().id, "a");
            let response = ipmi.submit(crate::Request { netfn: 6, lun: 0, command: 1, data: &[] }, &mut [0; 32])?;
            assert_eq!(response, crate::Response { completion_code: 0, data_len: 11 });
            self.0.set(true);
            Ok(())
        }
    }

    #[test]
    fn platform_dispatch_publishes_service_for_rust_consumers_and_stops_it_at_exit() {
        let mut storage = Storage::new();
        let consumed = Rc::new(Cell::new(false));
        let mut consumer = Consumer(consumed.clone()).into_component();
        let mut provider = ManageabilityComponent::<Platform>::new().into_component();
        assert!(consumer.initialize(&mut storage));
        assert!(provider.initialize(&mut storage));
        assert_eq!(consumer.run(&mut storage), Ok(false));
        assert_eq!(provider.run(&mut storage), Ok(false));

        let callback = Rc::new(RefCell::new(None));
        let callback_capture = callback.clone();
        let mut events = MockEventServices::new();
        events.expect_create_event_for_group().once().returning_st(move |guid, tpl, notify| {
            assert_eq!(guid, efi::EVENT_GROUP_EXIT_BOOT_SERVICES);
            assert_eq!(tpl, Tpl::Notify);
            *callback_capture.borrow_mut() = Some(notify);
            Ok(Event::from_raw(core::ptr::dangling_mut()).unwrap())
        });
        add_platform_services(&mut storage, events);

        assert_eq!(provider.run(&mut storage), Ok(true));
        assert_eq!(consumer.run(&mut storage), Ok(true));
        assert!(consumed.get());
        let ipmi = storage.get_service::<dyn Ipmi>().unwrap();
        callback.borrow_mut().as_mut().unwrap()(Event::from_raw(core::ptr::dangling_mut()).unwrap());
        assert_eq!(
            ipmi.submit(crate::Request { netfn: 6, lun: 0, command: 1, data: &[] }, &mut [0; 32]),
            Err(Error::Stopped)
        );
    }

    #[test]
    fn platform_dispatch_does_not_publish_service_when_exit_registration_fails() {
        let mut storage = Storage::new();
        let mut provider = ManageabilityComponent::<Platform>::new().into_component();
        assert!(provider.initialize(&mut storage));
        let mut events = MockEventServices::new();
        events.expect_create_event_for_group().once().returning(|_, _, _| Err(EventError::Internal));
        add_platform_services(&mut storage, events);

        assert_eq!(provider.run(&mut storage), Err(EfiError::Unsupported));
        assert!(storage.get_service::<dyn Ipmi>().is_none());
    }

    #[test]
    fn protocol_installer_uses_injected_protocol_service() {
        use patina::component::service::uefi_services::handle::Handle;

        let mut storage = Storage::new();
        let mut installer = IpmiProtocolInstaller::new().into_component();
        assert!(installer.initialize(&mut storage));
        assert_eq!(installer.run(&mut storage), Ok(false));
        let mut protocols = MockProtocolServices::new();
        protocols.expect_locate_interface().once().returning(|_| Err(ProtocolError::NotFound));
        protocols.expect_install_interface().once().returning(|handle, guid, _| {
            assert!(handle.is_none());
            assert_eq!(guid, IPMI_PROTOCOL_GUID);
            Ok(Handle::from_raw(core::ptr::dangling_mut()).unwrap())
        });
        storage.add_service(TestService::<dyn ProtocolServices>(Box::new(protocols)));
        storage.add_service(crate::service::tests::service().0);
        assert_eq!(installer.run(&mut storage), Ok(true));
    }
}
