//! The hosts of the sandboxes whose egress the flow double is asked to change, or that it is asked
//! to destroy.

use std::{collections::HashSet, time::Duration};

use super::Engine;

/// Which hosts answer an egress change or a destroy, and which were asked.
#[derive(Default)]
pub(in crate::runner::service) struct EgressHosts {
    /// The instances whose host does not answer for as long as they are listed here,
    /// as one busy with a command does not.
    pub(in crate::runner::service) silent: HashSet<String>,
    /// The instance of every change and destroy that reached a host, in order.
    pub(in crate::runner::service) asked: Vec<String>,
}

impl Engine {
    /// Records that `instance`'s host was asked, and waits for as long as it is silent.
    pub(super) fn ask_egress_host(&self, instance: &soma::InstanceId) {
        let name = instance.as_str().to_owned();
        self.egress_hosts.lock().expect("hosts").asked.push(name);
        let silent = || {
            let hosts = self.egress_hosts.lock().expect("hosts");
            hosts.silent.contains(instance.as_str())
        };
        while silent() {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}
