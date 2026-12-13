//! In-process test receiver. Simulate a successful write using the production receipt.
use aigit_agent::contract::{HookEvent, HookInput, HookResolvers, Host, Reply};
use aigit_agent::core::delivery::receipt::{Receipt, decide_bound};

fn consume((reply, receipt): (Reply, Option<Receipt>)) -> Reply {
    if let Some(receipt) = receipt {
        assert!(receipt.confirm().unwrap());
    }
    reply
}

pub fn input(input: &HookInput, resolvers: &dyn HookResolvers) -> Reply {
    consume(decide_bound(input, resolvers).unwrap())
}

pub fn decide(host: &dyn Host, event: &HookEvent) -> Reply {
    consume(aigit_agent::decide::decide(host, event))
}
