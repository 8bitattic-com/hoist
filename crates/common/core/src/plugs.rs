//! What is plugged into a console's ports.

/// Which device is in each port, by its number in
/// [`PortInfo::devices`](crate::game::PortInfo), and which controllers are
/// plugged in, by theirs. It outlives a reset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Plugs<const PORTS: usize, const CONTROLLERS: usize> {
    devices: [Option<u32>; PORTS],
    connected: [bool; CONTROLLERS],
}

impl<const PORTS: usize, const CONTROLLERS: usize> Default for Plugs<PORTS, CONTROLLERS> {
    /// The first device in every port, and every controller plugged in.
    fn default() -> Self {
        Plugs {
            devices: [Some(0); PORTS],
            connected: [true; CONTROLLERS],
        }
    }
}

impl<const PORTS: usize, const CONTROLLERS: usize> Plugs<PORTS, CONTROLLERS> {
    /// Put `device` into `port`, or leave it empty.
    pub fn plug(&mut self, port: u32, device: Option<u32>) {
        if let Some(d) = self.devices.get_mut(port as usize) {
            *d = device;
        }
    }

    pub fn connect(&mut self, controller: u32, connected: bool) {
        if let Some(c) = self.connected.get_mut(controller as usize) {
            *c = connected;
        }
    }

    /// The device in `port`, if any.
    pub fn device(&self, port: usize) -> Option<u32> {
        self.devices[port]
    }

    /// Whether `port` has `device`, and `controller` is plugged into that.
    pub fn has(&self, port: usize, device: u32, controller: usize) -> bool {
        self.devices[port] == Some(device) && self.connected[controller]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_controller_needs_its_device_and_itself() {
        let mut plugs = Plugs::<2, 5>::default();
        assert!(plugs.has(0, 0, 0) && plugs.has(1, 0, 4));
        plugs.connect(4, false);
        assert!(!plugs.has(1, 0, 4));
        // It stays unplugged whatever is in the port.
        plugs.plug(1, Some(1));
        assert_eq!(plugs.device(1), Some(1));
        assert!(plugs.has(1, 1, 3) && !plugs.has(1, 1, 4));
        plugs.plug(1, None);
        assert!(!plugs.has(1, 1, 3));
        plugs.connect(4, true);
        plugs.plug(1, Some(0));
        assert!(plugs.has(1, 0, 4) && plugs.has(0, 0, 0));
        // What the console hasn't got.
        plugs.plug(2, None);
        plugs.connect(5, false);
    }
}
