#!/usr/bin/env bash
# Download freely distributed test ROMs into test-roms/<console>/<suite>/ (git-ignored).
set -euo pipefail
cd "$(dirname "$0")/.."
get() { mkdir -p "$(dirname "$1")"; curl -fsSL -o "$1" "$2"; }

# Game Boy: the c-sp collection, which bundles Blargg's tests, mooneye, SameSuite,
# the Mealybug Tearoom tests and the acid2 tests with their reference images.
gb=test-roms/gb
rm -rf $gb
get $gb/bundle.zip "https://github.com/c-sp/game-boy-test-roms/releases/download/v7.0/game-boy-test-roms-v7.0.zip"
unzip -q -o $gb/bundle.zip 'blargg/*' 'mooneye-test-suite/*' 'same-suite/*' \
    'mealybug-tearoom-tests/*' 'dmg-acid2/*' 'cgb-acid2/*' -d $gb
rm $gb/bundle.zip
echo "Game Boy test ROMs in $gb"

# NES: nestest (with its log), CPU, picture chip, sound chip and MMC3 tests.
nes=test-roms/nes
roms=https://raw.githubusercontent.com/christopherpow/nes-test-roms/master
get $nes/nestest/nestest.nes "$roms/other/nestest.nes"
get $nes/nestest/nestest.log "$roms/other/nestest.log"
get $nes/cpu/official_only.nes "$roms/instr_test-v5/official_only.nes"
get $nes/cpu/cpu_timing_test.nes "$roms/cpu_timing_test6/cpu_timing_test.nes"
get $nes/ppu/vbl_nmi/01-vbl_basics.nes "$roms/ppu_vbl_nmi/rom_singles/01-vbl_basics.nes"
get $nes/ppu/vbl_nmi/02-vbl_set_time.nes "$roms/ppu_vbl_nmi/rom_singles/02-vbl_set_time.nes"
get $nes/ppu/vbl_nmi/03-vbl_clear_time.nes "$roms/ppu_vbl_nmi/rom_singles/03-vbl_clear_time.nes"
get $nes/ppu/vbl_nmi/04-nmi_control.nes "$roms/ppu_vbl_nmi/rom_singles/04-nmi_control.nes"
get $nes/ppu/vbl_nmi/05-nmi_timing.nes "$roms/ppu_vbl_nmi/rom_singles/05-nmi_timing.nes"
get $nes/ppu/vbl_nmi/06-suppression.nes "$roms/ppu_vbl_nmi/rom_singles/06-suppression.nes"
get $nes/ppu/vbl_nmi/07-nmi_on_timing.nes "$roms/ppu_vbl_nmi/rom_singles/07-nmi_on_timing.nes"
get $nes/ppu/vbl_nmi/08-nmi_off_timing.nes "$roms/ppu_vbl_nmi/rom_singles/08-nmi_off_timing.nes"
get $nes/ppu/vbl_nmi/09-even_odd_frames.nes "$roms/ppu_vbl_nmi/rom_singles/09-even_odd_frames.nes"
get $nes/ppu/vbl_nmi/10-even_odd_timing.nes "$roms/ppu_vbl_nmi/rom_singles/10-even_odd_timing.nes"
get $nes/ppu/sprite_hit/01.basics.nes "$roms/sprite_hit_tests_2005.10.05/01.basics.nes"
get $nes/ppu/sprite_hit/02.alignment.nes "$roms/sprite_hit_tests_2005.10.05/02.alignment.nes"
get $nes/ppu/sprite_hit/03.corners.nes "$roms/sprite_hit_tests_2005.10.05/03.corners.nes"
get $nes/ppu/sprite_hit/04.flip.nes "$roms/sprite_hit_tests_2005.10.05/04.flip.nes"
get $nes/ppu/sprite_hit/05.left_clip.nes "$roms/sprite_hit_tests_2005.10.05/05.left_clip.nes"
get $nes/ppu/sprite_hit/06.right_edge.nes "$roms/sprite_hit_tests_2005.10.05/06.right_edge.nes"
get $nes/ppu/sprite_hit/07.screen_bottom.nes "$roms/sprite_hit_tests_2005.10.05/07.screen_bottom.nes"
get $nes/ppu/sprite_hit/08.double_height.nes "$roms/sprite_hit_tests_2005.10.05/08.double_height.nes"
get $nes/ppu/sprite_hit/09.timing_basics.nes "$roms/sprite_hit_tests_2005.10.05/09.timing_basics.nes"
get $nes/ppu/sprite_hit/10.timing_order.nes "$roms/sprite_hit_tests_2005.10.05/10.timing_order.nes"
get $nes/ppu/sprite_hit/11.edge_timing.nes "$roms/sprite_hit_tests_2005.10.05/11.edge_timing.nes"
get $nes/ppu/oam_read.nes "$roms/oam_read/oam_read.nes"
get $nes/apu/1-len_ctr.nes "$roms/apu_test/rom_singles/1-len_ctr.nes"
get $nes/apu/2-len_table.nes "$roms/apu_test/rom_singles/2-len_table.nes"
get $nes/apu/3-irq_flag.nes "$roms/apu_test/rom_singles/3-irq_flag.nes"
get $nes/apu/4-jitter.nes "$roms/apu_test/rom_singles/4-jitter.nes"
get $nes/apu/5-len_timing.nes "$roms/apu_test/rom_singles/5-len_timing.nes"
get $nes/apu/6-irq_flag_timing.nes "$roms/apu_test/rom_singles/6-irq_flag_timing.nes"
get $nes/apu/7-dmc_basics.nes "$roms/apu_test/rom_singles/7-dmc_basics.nes"
get $nes/apu/8-dmc_rates.nes "$roms/apu_test/rom_singles/8-dmc_rates.nes"
get $nes/mmc3/1-clocking.nes "$roms/mmc3_test_2/rom_singles/1-clocking.nes"
get $nes/mmc3/2-details.nes "$roms/mmc3_test_2/rom_singles/2-details.nes"
get $nes/mmc3/3-A12_clocking.nes "$roms/mmc3_test_2/rom_singles/3-A12_clocking.nes"
get $nes/mmc3/4-scanline_timing.nes "$roms/mmc3_test_2/rom_singles/4-scanline_timing.nes"
get $nes/mmc3/5-MMC3.nes "$roms/mmc3_test_2/rom_singles/5-MMC3.nes"
echo "NES test ROMs in $nes"

# Super NES: gilyon's 65816 and SPC700 instruction tests, from their release archive.
snes=test-roms/snes
get $snes/snes-tests.zip "https://github.com/gilyon/snes-tests/releases/download/v1.4/snes-tests.zip"
unzip -q -o -j $snes/snes-tests.zip cputest/cputest-full.sfc spctest/spctest.sfc -d $snes
rm $snes/snes-tests.zip
echo "Super NES test ROMs in $snes"

# PlayStation: JaCzekanski's ps1-tests, each with a real console's log. They
# run on a BIOS, which can't be fetched: point HOIST_PS1_BIOS at one.
ps1=test-roms/ps1
rm -rf $ps1
get $ps1/tests.zip "https://github.com/JaCzekanski/ps1-tests/releases/download/build-158/tests.zip"
unzip -q -o $ps1/tests.zip -d $ps1
rm $ps1/tests.zip
echo "PlayStation tests in $ps1 (set HOIST_PS1_BIOS to run them)"
