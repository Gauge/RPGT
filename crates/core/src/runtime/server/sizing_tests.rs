use super::*;
use crate::harness::{SEPARATE_VRAM_RESERVE, SHARED_VRAM_RESERVE};

#[test]
fn one_step_slot_count_never_exceeds_two_step_across_vram_table() {
    const MIB: u64 = 1 << 20;
    let base_vram_mib = [
        0u64, 512, 1024, 1536, 2048, 2560, 3072, 4096, 5120, 6144, 7168, 7852, 8192, 10240, 12288,
        16384, 24576,
    ];
    let mut checked_models = 0;

    for entry in crate::runtime::catalogue_models().unwrap() {
        let Some(speed) = &entry.speed else {
            continue;
        };
        let profile = crate::runtime::prompt_profile(&entry.prompt_profile).unwrap();
        let Some(conc) = &profile.concurrency else {
            continue;
        };
        checked_models += 1;
        let one_slot = speed.one_slot_vram_mib * MIB;
        let kv = conc.kv_mib_per_slot * MIB;

        for reserve in [SHARED_VRAM_RESERVE, SEPARATE_VRAM_RESERVE] {
            let sizing = SlotSizing {
                ram_bytes: Some(32 << 30),
                kv_bytes: kv,
                one_slot_vram_bytes: Some(one_slot),
                host_ram_bytes_per_slot: conc.host_ram_bytes_per_slot(),
                widths: conc.cuda_slots.clone(),
                cuda_uuid: Some("GPU-test".into()),
                vram_cap: None,
                vram_reserve: reserve,
                test_memory: None,
            };

            let mut table: Vec<Option<u64>> = vec![None];
            table.extend(base_vram_mib.iter().map(|mib| Some(mib * MIB)));
            for &w in &conc.cuda_slots {
                let extra_kv = (w.saturating_sub(1) as u64) * kv;
                for exact in [
                    one_slot.saturating_add(reserve).saturating_add(extra_kv),
                    one_slot
                        .saturating_add(ONE_SLOT_VRAM_MARGIN)
                        .saturating_add(reserve)
                        .saturating_add(extra_kv),
                ] {
                    table.push(Some(exact.saturating_sub(1)));
                    table.push(Some(exact));
                    table.push(Some(exact.saturating_add(1)));
                }
            }

            for pre_vram in table {
                let hw = |vram| SlotHardware {
                    self_host: true,
                    on_gpu: true,
                    available_vram_bytes: vram,
                    total_ram_bytes: sizing.ram_bytes,
                    available_ram_bytes: Some(24 << 30),
                    latency_rising: false,
                    vram_reserve_bytes: reserve,
                };
                let (one_step, _) = sizing
                    .pre_start_fit(&hw(pre_vram))
                    .expect("recorded one_slot_vram_mib enables one-step sizing");
                let post_one_slot_vram = pre_vram.map(|v| v.saturating_sub(one_slot));
                let (two_step, _) = sizing.fit(&hw(post_one_slot_vram));
                assert!(
                    one_step <= two_step,
                    "model={} reserve={} MiB pre_vram={:?}: one_step={} > two_step={}",
                    entry.id,
                    reserve >> 20,
                    pre_vram.map(|v| v >> 20),
                    one_step,
                    two_step,
                );
            }

            // Sanity check: with ample VRAM, one-step still reaches the
            // model's maximum proven slot count (not trivially 1).
            let max_width = conc.cuda_slots.iter().copied().max().unwrap_or(1);
            let (ample, _) = sizing
                .pre_start_fit(&SlotHardware {
                    self_host: true,
                    on_gpu: true,
                    available_vram_bytes: Some(24 << 30),
                    total_ram_bytes: sizing.ram_bytes,
                    available_ram_bytes: Some(24 << 30),
                    latency_rising: false,
                    vram_reserve_bytes: reserve,
                })
                .unwrap();
            assert_eq!(ample, max_width, "model={}", entry.id);
        }
    }
    assert!(checked_models >= 4, "expected catalogue CUDA models");
}
