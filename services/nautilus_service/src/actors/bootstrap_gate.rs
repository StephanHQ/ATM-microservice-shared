use std::fmt;
use std::sync::{Arc, Condvar, Mutex};

use nautilus_common::actor::data_actor::{DataActor, DataActorConfig, DataActorCore};
use nautilus_common::nautilus_actor;
use nautilus_model::identifiers::ActorId;

pub type BootstrapSignal = Arc<(Mutex<bool>, Condvar)>;

pub struct BootstrapGateActor {
    core: DataActorCore,
    signal: BootstrapSignal,
}

nautilus_actor!(BootstrapGateActor);

impl fmt::Debug for BootstrapGateActor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "BootstrapGateActor")
    }
}

impl BootstrapGateActor {
    pub fn new(signal: BootstrapSignal) -> Self {
        Self {
            core: DataActorCore::new(DataActorConfig {
                actor_id: Some(ActorId::from("BootstrapGate")),
                ..Default::default()
            }),
            signal,
        }
    }
}

impl DataActor for BootstrapGateActor {
    fn on_start(&mut self) -> anyhow::Result<()> {
        let (lock, cvar) = &*self.signal;
        tokio::task::block_in_place(|| {
            let guard = lock.lock().unwrap();
            let _guard = cvar.wait_while(guard, |ready| !*ready);
        });
        Ok(())
    }
}
