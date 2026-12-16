// r27-pool: the surge ceiling follows the machine.
//
// Measured in a 4 vCPU farm VM (sweep r27final1-0505 and the r27-pool A/B):
// the second creation of a run opened a surge of up to eight pwsh spares at
// normal class, which held every core for one to three seconds. The claimed
// pane was fine, but the `psmux new-window` client the user (or a script) had
// just started could not get the CPU to finish: the command took 1.0 s calm
// and 1.7 to 2.7 s loaded where it takes 40 ms otherwise. The ceiling is now
// half the logical processors, and a machine whose ceiling leaves no room
// above the configured depth does not surge at all, so its refills keep
// booting below normal.

use crate::types::{surge_max_for_cpus, WarmPool, WARM_POOL_SURGE_MAX};

fn run_of_two(pool: &mut WarmPool) {
    pool.note_claim(true);
    pool.note_claim(true);
}

#[test]
fn r27_pool_ceiling_is_half_the_processors_capped() {
    assert_eq!(surge_max_for_cpus(1), 0);
    assert_eq!(surge_max_for_cpus(2), 1);
    assert_eq!(surge_max_for_cpus(4), 2);
    assert_eq!(surge_max_for_cpus(8), 4);
    assert_eq!(surge_max_for_cpus(16), WARM_POOL_SURGE_MAX);
    assert_eq!(surge_max_for_cpus(32), WARM_POOL_SURGE_MAX, "a big machine keeps the old ceiling");
}

#[test]
fn r27_pool_four_cpus_never_surge_at_the_default_depth() {
    let mut pool = WarmPool::new(3);
    pool.surge_max = surge_max_for_cpus(4);
    run_of_two(&mut pool);
    assert!(!pool.is_surging(), "no room above depth 3 on 4 CPUs: refills must stay below normal");
    assert_eq!(pool.effective_target(false), 3, "the depth itself is never cut");
    assert_eq!(pool.trim_surplus(), 0);
}

#[test]
fn r27_pool_eight_cpus_surge_to_their_ceiling() {
    let mut pool = WarmPool::new(3);
    pool.surge_max = surge_max_for_cpus(8);
    run_of_two(&mut pool);
    assert!(pool.is_surging());
    assert_eq!(pool.effective_target(false), 4, "3 x 4 capped at the 8 CPU ceiling of 4");
}

#[test]
fn r27_pool_a_large_depth_is_kept_on_a_small_machine() {
    let mut pool = WarmPool::new(5);
    pool.surge_max = surge_max_for_cpus(4);
    run_of_two(&mut pool);
    assert!(!pool.is_surging());
    assert_eq!(pool.effective_target(false), 5, "warm-pool-size 5 is honoured whatever the ceiling");
}

#[test]
fn r27_pool_a_new_pool_keeps_the_compiled_ceiling() {
    let mut pool = WarmPool::new(2);
    run_of_two(&mut pool);
    assert!(pool.is_surging());
    assert_eq!(pool.effective_target(false), WARM_POOL_SURGE_MAX);
}
