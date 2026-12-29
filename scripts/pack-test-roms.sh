#!/usr/bin/env bash
# Gather freely distributed test ROMs from where they are published, and pack each
# console's as out/test-roms/<console>/roms-v<version>.tar.gz, for the host that
# fetch-test-roms.sh gets them from:
#   pack-test-roms.sh <version> [gb|nes|snes|ps1|n64|sms|genesis|gba]...
# Hosts and caches keep an archive for good, so a change needs a new version. The
# same files always make the same archive. Prints fetch-test-roms.sh's list of them.
# The PlayStation's needs Docker, to build its BIOS and sound tests.
set -euo pipefail
version=${1:?usage: pack-test-roms.sh <version> [console]...}
shift
cd "$(dirname "$0")/.."
scripts=$PWD/scripts
packed=$PWD/out/test-roms
mkdir -p out/test-rom-sources "$packed"
cd out/test-rom-sources

# Six retries wait about a minute in all, for a server that is briefly down.
get() { mkdir -p "$(dirname "$1")"; curl -fsSL --retry 6 -o "$1" "$2"; }

# Download "<file>|<url>" lines, several at a time. curl reads where each goes
# from a config file; it fails if any of them does.
get_all() {
    while IFS='|' read -r file url; do
        printf 'url = "%s"\noutput = "%s"\n' "$url" "$file"
    done | curl -fsSL --retry 6 --create-dirs --parallel --parallel-max 16 --fail-early -K -
}

# Notes where a console's files are from, with the licence there, which has to go
# with them: from <console> <GitHub repository> <commit or tag> [no licence].
from() {
    note=test-roms/$1/licences/${2#*/}.txt
    mkdir -p "$(dirname "$note")"
    printf 'From https://github.com/%s at %s\n\n' "$2" "$3" > "$note"
    if [ $# -gt 3 ]; then
        echo "It gives no licence." >> "$note"
    else
        curl -fsSL --retry 6 "https://raw.githubusercontent.com/$2/$3/LICENSE" >> "$note"
    fi
}

# Game Boy: the c-sp collection, which bundles Blargg's tests, mooneye, SameSuite,
# the Mealybug Tearoom tests and the acid2 tests with their reference images.
fetch_gb() {
    gb=test-roms/gb
    get $gb/bundle.zip "https://github.com/c-sp/game-boy-test-roms/releases/download/v7.0/game-boy-test-roms-v7.0.zip"
    unzip -q -o $gb/bundle.zip 'blargg/*' 'mooneye-test-suite/*' 'same-suite/*' \
        'mealybug-tearoom-tests/*' 'dmg-acid2/*' 'cgb-acid2/*' -d $gb
    rm $gb/bundle.zip
    from gb c-sp/game-boy-test-roms v7.0
    from gb Gekkio/mooneye-test-suite 31510e12eea6286d36eea060a6adde755e1067aa
    from gb LIJI32/SameSuite f15645fb049a47ea235f6d2c9a033e72d8087901
    from gb mattcurrie/mealybug-tearoom-tests 70e88fb90b59d19dfbb9c3ac36c64105202bb1f4
    from gb mattcurrie/dmg-acid2 8a98ce731f96dde032ffb22ec36dc985d78fdb18
    from gb mattcurrie/cgb-acid2 04c6ca40cf75b6a93513fe596de4ab797efaff97
}

# NES: nestest (with its log), CPU, picture chip, sound chip and MMC3 tests, from
# one archive of their repository.
fetch_nes() {
    nes=test-roms/nes
    roms=$nes/repository
    get $roms.tar.gz "https://github.com/christopherpow/nes-test-roms/archive/95d8f621ae55cee0d09b91519a8989ae0e64753b.tar.gz"
    mkdir -p $roms
    tar -xzf $roms.tar.gz --strip-components=1 -C $roms
    while IFS='|' read -r file from; do
        install -D -m 644 "$from" "$file"
    done <<LIST
$nes/nestest/nestest.nes|$roms/other/nestest.nes
$nes/nestest/nestest.log|$roms/other/nestest.log
$nes/cpu/official_only.nes|$roms/instr_test-v5/official_only.nes
$nes/cpu/cpu_timing_test.nes|$roms/cpu_timing_test6/cpu_timing_test.nes
$nes/ppu/vbl_nmi/01-vbl_basics.nes|$roms/ppu_vbl_nmi/rom_singles/01-vbl_basics.nes
$nes/ppu/vbl_nmi/02-vbl_set_time.nes|$roms/ppu_vbl_nmi/rom_singles/02-vbl_set_time.nes
$nes/ppu/vbl_nmi/03-vbl_clear_time.nes|$roms/ppu_vbl_nmi/rom_singles/03-vbl_clear_time.nes
$nes/ppu/vbl_nmi/04-nmi_control.nes|$roms/ppu_vbl_nmi/rom_singles/04-nmi_control.nes
$nes/ppu/vbl_nmi/05-nmi_timing.nes|$roms/ppu_vbl_nmi/rom_singles/05-nmi_timing.nes
$nes/ppu/vbl_nmi/06-suppression.nes|$roms/ppu_vbl_nmi/rom_singles/06-suppression.nes
$nes/ppu/vbl_nmi/07-nmi_on_timing.nes|$roms/ppu_vbl_nmi/rom_singles/07-nmi_on_timing.nes
$nes/ppu/vbl_nmi/08-nmi_off_timing.nes|$roms/ppu_vbl_nmi/rom_singles/08-nmi_off_timing.nes
$nes/ppu/vbl_nmi/09-even_odd_frames.nes|$roms/ppu_vbl_nmi/rom_singles/09-even_odd_frames.nes
$nes/ppu/vbl_nmi/10-even_odd_timing.nes|$roms/ppu_vbl_nmi/rom_singles/10-even_odd_timing.nes
$nes/ppu/sprite_hit/01.basics.nes|$roms/sprite_hit_tests_2005.10.05/01.basics.nes
$nes/ppu/sprite_hit/02.alignment.nes|$roms/sprite_hit_tests_2005.10.05/02.alignment.nes
$nes/ppu/sprite_hit/03.corners.nes|$roms/sprite_hit_tests_2005.10.05/03.corners.nes
$nes/ppu/sprite_hit/04.flip.nes|$roms/sprite_hit_tests_2005.10.05/04.flip.nes
$nes/ppu/sprite_hit/05.left_clip.nes|$roms/sprite_hit_tests_2005.10.05/05.left_clip.nes
$nes/ppu/sprite_hit/06.right_edge.nes|$roms/sprite_hit_tests_2005.10.05/06.right_edge.nes
$nes/ppu/sprite_hit/07.screen_bottom.nes|$roms/sprite_hit_tests_2005.10.05/07.screen_bottom.nes
$nes/ppu/sprite_hit/08.double_height.nes|$roms/sprite_hit_tests_2005.10.05/08.double_height.nes
$nes/ppu/sprite_hit/09.timing_basics.nes|$roms/sprite_hit_tests_2005.10.05/09.timing_basics.nes
$nes/ppu/sprite_hit/10.timing_order.nes|$roms/sprite_hit_tests_2005.10.05/10.timing_order.nes
$nes/ppu/sprite_hit/11.edge_timing.nes|$roms/sprite_hit_tests_2005.10.05/11.edge_timing.nes
$nes/ppu/oam_read.nes|$roms/oam_read/oam_read.nes
$nes/apu/1-len_ctr.nes|$roms/apu_test/rom_singles/1-len_ctr.nes
$nes/apu/2-len_table.nes|$roms/apu_test/rom_singles/2-len_table.nes
$nes/apu/3-irq_flag.nes|$roms/apu_test/rom_singles/3-irq_flag.nes
$nes/apu/4-jitter.nes|$roms/apu_test/rom_singles/4-jitter.nes
$nes/apu/5-len_timing.nes|$roms/apu_test/rom_singles/5-len_timing.nes
$nes/apu/6-irq_flag_timing.nes|$roms/apu_test/rom_singles/6-irq_flag_timing.nes
$nes/apu/7-dmc_basics.nes|$roms/apu_test/rom_singles/7-dmc_basics.nes
$nes/apu/8-dmc_rates.nes|$roms/apu_test/rom_singles/8-dmc_rates.nes
$nes/mmc3/1-clocking.nes|$roms/mmc3_test_2/rom_singles/1-clocking.nes
$nes/mmc3/2-details.nes|$roms/mmc3_test_2/rom_singles/2-details.nes
$nes/mmc3/3-A12_clocking.nes|$roms/mmc3_test_2/rom_singles/3-A12_clocking.nes
$nes/mmc3/4-scanline_timing.nes|$roms/mmc3_test_2/rom_singles/4-scanline_timing.nes
$nes/mmc3/5-MMC3.nes|$roms/mmc3_test_2/rom_singles/5-MMC3.nes
LIST
    rm -rf $roms $roms.tar.gz
    from nes christopherpow/nes-test-roms 95d8f621ae55cee0d09b91519a8989ae0e64753b none
}

# Super NES: gilyon's 65816 and SPC700 instruction tests, from their release archive.
fetch_snes() {
    snes=test-roms/snes
    get $snes/snes-tests.zip "https://github.com/gilyon/snes-tests/releases/download/v1.4/snes-tests.zip"
    unzip -q -o -j $snes/snes-tests.zip cputest/cputest-full.sfc spctest/spctest.sfc -d $snes
    rm $snes/snes-tests.zip
    from snes gilyon/snes-tests v1.4
}

# PlayStation: JaCzekanski's ps1-tests, each with a real console's log, the free
# BIOS they run on, and nugget's sound tests, both built here.
fetch_ps1() {
    ps1=test-roms/ps1
    get $ps1/tests.zip "https://github.com/JaCzekanski/ps1-tests/releases/download/build-158/tests.zip"
    unzip -q -o $ps1/tests.zip -d $ps1
    rm $ps1/tests.zip
    from ps1 JaCzekanski/ps1-tests build-158
    docker build -q -o $ps1 - < "$scripts/openbios.Dockerfile"
    for repo in nugget libcester; do
        commit=$(sed -n "s|.*/$repo/tar.gz/\([0-9a-f]*\).*|\1|p" "$scripts/openbios.Dockerfile")
        from ps1 pcsx-redux/$repo "$commit"
    done
}

# Nintendo 64: PeterLemon's tests, which draw a pass or fail per case, each
# with a screenshot of its results. The repository is large, so these come
# a file at a time.
fetch_n64() {
    n64=test-roms/n64
    lemon=https://raw.githubusercontent.com/PeterLemon/N64/7085543e4a19d8c539fc9e0a4d2869e788b4ed4b
    while IFS= read -r f; do
        echo "$n64/$f|$lemon/${f// /%20}"
    done <<'LIST' | get_all
CPUTest/CP0/COP0Cause/COP0Cause.N64
CPUTest/CP0/COP0Cause/COP0Cause.png
CPUTest/CP0/COP0Register/COP0Register - after overflow.png
CPUTest/CP0/COP0Register/COP0Register - before overflow.png
CPUTest/CP0/COP0Register/COP0Register.N64
CPUTest/CP1/ABS/CP1ABS.N64
CPUTest/CP1/ABS/CP1ABS.png
CPUTest/CP1/ADD/CP1ADD.N64
CPUTest/CP1/ADD/CP1ADD.png
CPUTest/CP1/C/EQ/CP1CEQ.N64
CPUTest/CP1/C/EQ/CP1CEQ.png
CPUTest/CP1/C/F/CP1CF.N64
CPUTest/CP1/C/F/CP1CF.png
CPUTest/CP1/C/FPUCompare/FPUCompare-c.eq.s.N64
CPUTest/CP1/C/FPUCompare/FPUCompare-c.eq.s.png
CPUTest/CP1/C/FPUCompare/FPUCompare-c.f.s.N64
CPUTest/CP1/C/FPUCompare/FPUCompare-c.f.s.png
CPUTest/CP1/C/FPUCompare/FPUCompare-c.le.s.N64
CPUTest/CP1/C/FPUCompare/FPUCompare-c.le.s.png
CPUTest/CP1/C/FPUCompare/FPUCompare-c.lt.s.N64
CPUTest/CP1/C/FPUCompare/FPUCompare-c.lt.s.png
CPUTest/CP1/C/FPUCompare/FPUCompare-c.nge.s.N64
CPUTest/CP1/C/FPUCompare/FPUCompare-c.nge.s.png
CPUTest/CP1/C/FPUCompare/FPUCompare-c.ngl.s.N64
CPUTest/CP1/C/FPUCompare/FPUCompare-c.ngl.s.png
CPUTest/CP1/C/FPUCompare/FPUCompare-c.ngle.s.N64
CPUTest/CP1/C/FPUCompare/FPUCompare-c.ngle.s.png
CPUTest/CP1/C/FPUCompare/FPUCompare-c.ngt.s.N64
CPUTest/CP1/C/FPUCompare/FPUCompare-c.ngt.s.png
CPUTest/CP1/C/FPUCompare/FPUCompare-c.ole.s.N64
CPUTest/CP1/C/FPUCompare/FPUCompare-c.ole.s.png
CPUTest/CP1/C/FPUCompare/FPUCompare-c.olt.s.N64
CPUTest/CP1/C/FPUCompare/FPUCompare-c.olt.s.png
CPUTest/CP1/C/FPUCompare/FPUCompare-c.seq.s.N64
CPUTest/CP1/C/FPUCompare/FPUCompare-c.seq.s.png
CPUTest/CP1/C/FPUCompare/FPUCompare-c.sf.s.N64
CPUTest/CP1/C/FPUCompare/FPUCompare-c.sf.s.png
CPUTest/CP1/C/FPUCompare/FPUCompare-c.ueq.s.N64
CPUTest/CP1/C/FPUCompare/FPUCompare-c.ueq.s.png
CPUTest/CP1/C/FPUCompare/FPUCompare-c.ule.s.N64
CPUTest/CP1/C/FPUCompare/FPUCompare-c.ule.s.png
CPUTest/CP1/C/FPUCompare/FPUCompare-c.ult.s.N64
CPUTest/CP1/C/FPUCompare/FPUCompare-c.ult.s.png
CPUTest/CP1/C/FPUCompare/FPUCompare-c.un.s.N64
CPUTest/CP1/C/FPUCompare/FPUCompare-c.un.s.png
CPUTest/CP1/C/LE/CP1CLE.N64
CPUTest/CP1/C/LE/CP1CLE.png
CPUTest/CP1/C/LT/CP1CLT.N64
CPUTest/CP1/C/LT/CP1CLT.png
CPUTest/CP1/C/NGE/CP1CNGE.N64
CPUTest/CP1/C/NGE/CP1CNGE.png
CPUTest/CP1/C/NGL/CP1CNGL.N64
CPUTest/CP1/C/NGL/CP1CNGL.png
CPUTest/CP1/C/NGLE/CP1CNGLE.N64
CPUTest/CP1/C/NGLE/CP1CNGLE.png
CPUTest/CP1/C/NGT/CP1CNGT.N64
CPUTest/CP1/C/NGT/CP1CNGT.png
CPUTest/CP1/C/OLE/CP1COLE.N64
CPUTest/CP1/C/OLE/CP1COLE.png
CPUTest/CP1/C/OLT/CP1COLT.N64
CPUTest/CP1/C/OLT/CP1COLT.png
CPUTest/CP1/C/SEQ/CP1CSEQ.N64
CPUTest/CP1/C/SEQ/CP1CSEQ.png
CPUTest/CP1/C/SF/CP1CSF.N64
CPUTest/CP1/C/SF/CP1CSF.png
CPUTest/CP1/C/UEQ/CP1CUEQ.N64
CPUTest/CP1/C/UEQ/CP1CUEQ.png
CPUTest/CP1/C/ULE/CP1CULE.N64
CPUTest/CP1/C/ULE/CP1CULE.png
CPUTest/CP1/C/ULT/CP1CULT.N64
CPUTest/CP1/C/ULT/CP1CULT.png
CPUTest/CP1/C/UN/CP1CUN.N64
CPUTest/CP1/C/UN/CP1CUN.png
CPUTest/CP1/CEIL/CP1CEIL.N64
CPUTest/CP1/CEIL/CP1CEIL.png
CPUTest/CP1/COP1FullMode/COP1FullMode.N64
CPUTest/CP1/COP1FullMode/COP1FullMode.png
CPUTest/CP1/CVT/CP1CVT.N64
CPUTest/CP1/CVT/CP1CVT.png
CPUTest/CP1/DIV/CP1DIV.N64
CPUTest/CP1/DIV/CP1DIV.png
CPUTest/CP1/FLOOR/CP1FLOOR.N64
CPUTest/CP1/FLOOR/CP1FLOOR.png
CPUTest/CP1/MUL/CP1MUL.N64
CPUTest/CP1/MUL/CP1MUL.png
CPUTest/CP1/NEG/CP1NEG.N64
CPUTest/CP1/NEG/CP1NEG.png
CPUTest/CP1/ROUND/CP1ROUND.N64
CPUTest/CP1/ROUND/CP1ROUND.png
CPUTest/CP1/SQRT/CP1SQRT.N64
CPUTest/CP1/SQRT/CP1SQRT.png
CPUTest/CP1/SUB/CP1SUB.N64
CPUTest/CP1/SUB/CP1SUB.png
CPUTest/CP1/TIMINGNTSC/CP1TIMINGNTSC.N64
CPUTest/CP1/TRUNC/CP1TRUNC.N64
CPUTest/CP1/TRUNC/CP1TRUNC.png
CPUTest/CPU/ADD/CPUADD.N64
CPUTest/CPU/ADD/CPUADD.png
CPUTest/CPU/ADDU/CPUADDU.N64
CPUTest/CPU/ADDU/CPUADDU.png
CPUTest/CPU/AND/CPUAND.N64
CPUTest/CPU/AND/CPUAND.png
CPUTest/CPU/DADD/CPUDADD.N64
CPUTest/CPU/DADD/CPUDADD.png
CPUTest/CPU/DADDU/CPUDADDU.N64
CPUTest/CPU/DADDU/CPUDADDU.png
CPUTest/CPU/DDIV/CPUDDIV.N64
CPUTest/CPU/DDIV/CPUDDIV.png
CPUTest/CPU/DDIVU/CPUDDIVU.N64
CPUTest/CPU/DDIVU/CPUDDIVU.png
CPUTest/CPU/DIV/CPUDIV.N64
CPUTest/CPU/DIV/CPUDIV.png
CPUTest/CPU/DIVU/CPUDIVU.N64
CPUTest/CPU/DIVU/CPUDIVU.png
CPUTest/CPU/DMULT/CPUDMULT.N64
CPUTest/CPU/DMULT/CPUDMULT.png
CPUTest/CPU/DMULTU/CPUDMULTU.N64
CPUTest/CPU/DMULTU/CPUDMULTU.png
CPUTest/CPU/DSUB/CPUDSUB.N64
CPUTest/CPU/DSUB/CPUDSUB.png
CPUTest/CPU/DSUBU/CPUDSUBU.N64
CPUTest/CPU/DSUBU/CPUDSUBU.png
CPUTest/CPU/LOADSTORE/LB/CPULB.N64
CPUTest/CPU/LOADSTORE/LB/CPULB.png
CPUTest/CPU/LOADSTORE/LD/CPULD.N64
CPUTest/CPU/LOADSTORE/LD/CPULD.png
CPUTest/CPU/LOADSTORE/LH/CPULH.N64
CPUTest/CPU/LOADSTORE/LH/CPULH.png
CPUTest/CPU/LOADSTORE/LL_LLD_SC_SCD/LL_LLD_SC_SCD.N64
CPUTest/CPU/LOADSTORE/LL_LLD_SC_SCD/LL_LLD_SC_SCD.png
CPUTest/CPU/LOADSTORE/LW/CPULW.N64
CPUTest/CPU/LOADSTORE/LW/CPULW.png
CPUTest/CPU/LOADSTORE/SB/CPUSB.N64
CPUTest/CPU/LOADSTORE/SB/CPUSB.png
CPUTest/CPU/LOADSTORE/SD/CPUSD.N64
CPUTest/CPU/LOADSTORE/SD/CPUSD.png
CPUTest/CPU/LOADSTORE/SH/CPUSH.N64
CPUTest/CPU/LOADSTORE/SH/CPUSH.png
CPUTest/CPU/LOADSTORE/SW/CPUSW.N64
CPUTest/CPU/LOADSTORE/SW/CPUSW.png
CPUTest/CPU/MULT/CPUMULT.N64
CPUTest/CPU/MULT/CPUMULT.png
CPUTest/CPU/MULTU/CPUMULTU.N64
CPUTest/CPU/MULTU/CPUMULTU.png
CPUTest/CPU/NOR/CPUNOR.N64
CPUTest/CPU/NOR/CPUNOR.png
CPUTest/CPU/OR/CPUOR.N64
CPUTest/CPU/OR/CPUOR.png
CPUTest/CPU/SHIFT/DSLL/CPUDSLL.N64
CPUTest/CPU/SHIFT/DSLL/CPUDSLL.png
CPUTest/CPU/SHIFT/DSLL32/CPUDSLL32.N64
CPUTest/CPU/SHIFT/DSLL32/CPUDSLL32.png
CPUTest/CPU/SHIFT/DSLLV/CPUDSLLV.N64
CPUTest/CPU/SHIFT/DSLLV/CPUDSLLV.png
CPUTest/CPU/SHIFT/DSRA/CPUDSRA.N64
CPUTest/CPU/SHIFT/DSRA/CPUDSRA.png
CPUTest/CPU/SHIFT/DSRA32/CPUDSRA32.N64
CPUTest/CPU/SHIFT/DSRA32/CPUDSRA32.png
CPUTest/CPU/SHIFT/DSRAV/CPUDSRAV.N64
CPUTest/CPU/SHIFT/DSRAV/CPUDSRAV.png
CPUTest/CPU/SHIFT/DSRL/CPUDSRL.N64
CPUTest/CPU/SHIFT/DSRL/CPUDSRL.png
CPUTest/CPU/SHIFT/DSRL32/CPUDSRL32.N64
CPUTest/CPU/SHIFT/DSRL32/CPUDSRL32.png
CPUTest/CPU/SHIFT/DSRLV/CPUDSRLV.N64
CPUTest/CPU/SHIFT/DSRLV/CPUDSRLV.png
CPUTest/CPU/SHIFT/SLL/CPUSLL.N64
CPUTest/CPU/SHIFT/SLL/CPUSLL.png
CPUTest/CPU/SHIFT/SLLV/CPUSLLV.N64
CPUTest/CPU/SHIFT/SLLV/CPUSLLV.png
CPUTest/CPU/SHIFT/SRA/CPUSRA.N64
CPUTest/CPU/SHIFT/SRA/CPUSRA.png
CPUTest/CPU/SHIFT/SRAV/CPUSRAV.N64
CPUTest/CPU/SHIFT/SRAV/CPUSRAV.png
CPUTest/CPU/SHIFT/SRL/CPUSRL.N64
CPUTest/CPU/SHIFT/SRL/CPUSRL.png
CPUTest/CPU/SHIFT/SRLV/CPUSRLV.N64
CPUTest/CPU/SHIFT/SRLV/CPUSRLV.png
CPUTest/CPU/SUB/CPUSUB.N64
CPUTest/CPU/SUB/CPUSUB.png
CPUTest/CPU/SUBU/CPUSUBU.N64
CPUTest/CPU/SUBU/CPUSUBU.png
CPUTest/CPU/TIMINGNTSC/CPUTIMINGNTSC.N64
CPUTest/CPU/XOR/CPUXOR.N64
CPUTest/CPU/XOR/CPUXOR.png
CPUTest/DMAAlignment-PI-cart/DMAAlignment-PI-ROM-FROM.N64
CPUTest/DMAAlignment-PI-cart/DMAAlignment-PI-ROM-FROM.png
CPUTest/DMAAlignment-PI-cart/DMAAlignment-PI-ROM-FROM_large_2.N64
CPUTest/DMAAlignment-PI-cart/DMAAlignment-PI-ROM-FROM_large_2.png
CPUTest/DMAAlignment-PI-cart/DMAAlignment-PI-ROM-FROM_large_4.N64
CPUTest/DMAAlignment-PI-cart/DMAAlignment-PI-ROM-FROM_large_4.png
CPUTest/DMAAlignment-PI-cart/DMAAlignment-PI-ROM-FROM_large_6.N64
CPUTest/DMAAlignment-PI-cart/DMAAlignment-PI-ROM-FROM_large_6.png
CPUTest/Exceptions/Compare/ExceptionCompareDisabled.n64
CPUTest/Exceptions/Compare/ExceptionCompareDisabled.png
CPUTest/Exceptions/Compare/ExceptionCompareRegisters.n64
CPUTest/Exceptions/Compare/ExceptionCompareRegisters.png
CPUTest/Exceptions/Syscall/ExceptionSyscall.n64
CPUTest/Exceptions/Syscall/ExceptionSyscall.png
CPUTest/Exceptions/Syscall/ExceptionSyscallDelay.n64
CPUTest/Exceptions/Syscall/ExceptionSyscallDelay.png
CPUTest/Exceptions/Syscall/ExceptionSyscallDelay2.n64
CPUTest/Exceptions/Syscall/ExceptionSyscallDelay2.png
CPUTest/Exceptions/Syscall/ExceptionSyscallWhileInException.n64
CPUTest/Exceptions/Syscall/ExceptionSyscallWhileInException.png
CPUTest/Exceptions/TLB/ExceptionTLBReadMiss.n64
CPUTest/Exceptions/TLB/ExceptionTLBReadMiss.png
CPUTest/Exceptions/TLB/ExceptionTLBReadMissDelay.n64
CPUTest/Exceptions/TLB/ExceptionTLBReadMissDelay.png
CPUTest/Exceptions/TLB/ExceptionTLBReadMissNested.n64
CPUTest/Exceptions/TLB/ExceptionTLBReadMissNested.png
CPUTest/Exceptions/TLB/ExceptionTLBReadMissNestedDelay.n64
CPUTest/Exceptions/TLB/ExceptionTLBReadMissNestedDelay.png
CPUTest/Exceptions/TLB/ExceptionTLBWriteMiss.n64
CPUTest/Exceptions/TLB/ExceptionTLBWriteMiss.png
CPUTest/Exceptions/TLB/ExceptionTLBWriteMissDelay.n64
CPUTest/Exceptions/TLB/ExceptionTLBWriteMissDelay.png
CPUTest/Exceptions/Trap/ExceptionTEQ.n64
CPUTest/Exceptions/Trap/ExceptionTEQ.png
CPUTest/Exceptions/Trap/ExceptionTEQDelay.n64
CPUTest/Exceptions/Trap/ExceptionTEQDelay.png
CPUTest/Exceptions/Unaligned/ExceptionUnaligned.n64
CPUTest/Exceptions/Unaligned/ExceptionUnaligned.png
CPUTest/Exceptions/Unaligned/ExceptionUnalignedDelay.n64
CPUTest/Exceptions/Unaligned/ExceptionUnalignedDelay.png
CPUTest/Exceptions/VIIntr/ExceptionVIIntrDisabled.n64
CPUTest/Exceptions/VIIntr/ExceptionVIIntrDisabled.png
FrameBuffer/16BPP/FrameBufferCPU320x240/FrameBufferCPU16BPP320X240.N64
FrameBuffer/16BPP/FrameBufferCPU320x240/FrameBufferCPU16BPP320X240.png
FrameBuffer/32BPP/FrameBufferCPU640x480/FrameBufferCPU32BPP640X480.N64
FrameBuffer/32BPP/FrameBufferCPU640x480/FrameBufferCPU32BPP640X480.png
HelloWorld/16BPP/HelloWorldCPU320x240/HelloWorldCPU16BPP320X240.N64
HelloWorld/16BPP/HelloWorldCPU320x240/HelloWorldCPU16BPP320X240.png
HelloWorld/16BPP/HelloWorldRDP320x240/HelloWorldRDP16BPP320X240.N64
HelloWorld/16BPP/HelloWorldRDP320x240/HelloWorldRDP16BPP320X240.png
HelloWorld/32BPP/HelloWorldCPU320x240/HelloWorldCPU32BPP320X240.N64
HelloWorld/32BPP/HelloWorldCPU320x240/HelloWorldCPU32BPP320X240.png
HelloWorld/32BPP/HelloWorldRDP320x240/HelloWorldRDP32BPP320X240.N64
HelloWorld/32BPP/HelloWorldRDP320x240/HelloWorldRDP32BPP320X240.png
Interrupt/VI/InterruptVI.N64
Interrupt/VI/InterruptVI.png
RDP/16BPP/Line/FillLine/Cycle1FillLine320x240/Cycle1FillLine16BPP320X240.N64
RDP/16BPP/Line/FillLine/Cycle1FillLine320x240/Cycle1FillLine16BPP320X240.png
RDP/16BPP/Line/FillLine/FillLine320x240/FillLine16BPP320X240.N64
RDP/16BPP/Line/FillLine/FillLine320x240/FillLine16BPP320X240.png
RDP/16BPP/Line/Plot/FillLine/PlotFillLine16BPP320X240.N64
RDP/16BPP/Line/Plot/FillLine/PlotFillLine16BPP320X240.png
RDP/16BPP/Line/Rotate/FillLine/RotateFillLine16BPP320X240.N64
RDP/16BPP/Line/Rotate/FillLine/RotateFillLine16BPP320X240.png
RDP/16BPP/Rectangle/FillRectangle/Cycle1FillRectangle320x240/Cycle1FillRectangle16BPP320X240.N64
RDP/16BPP/Rectangle/FillRectangle/Cycle1FillRectangle320x240/Cycle1FillRectangle16BPP320X240.png
RDP/16BPP/Rectangle/FillRectangle/FillRectangle320x240/FillRectangle16BPP320X240.N64
RDP/16BPP/Rectangle/FillRectangle/FillRectangle320x240/FillRectangle16BPP320X240.png
RDP/16BPP/Rectangle/FillZBufferRectangle320x240/Cycle1FillZBufferRectangle16BPP320X240.N64
RDP/16BPP/Rectangle/FillZBufferRectangle320x240/Cycle1FillZBufferRectangle16BPP320X240.png
RDP/16BPP/Rectangle/TextureRectangle/CopyTextureRectangleRGBA16B320x240/CopyTextureRectangle16BPPRGBA16B320X240.N64
RDP/16BPP/Rectangle/TextureRectangle/CopyTextureRectangleRGBA16B320x240/CopyTextureRectangle16BPPRGBA16B320X240.png
RDP/16BPP/Rectangle/TextureRectangle/Cycle1TextureRectangleI4B320x240/Cycle1TextureRectangle16BPPI4B320X240.N64
RDP/16BPP/Rectangle/TextureRectangle/Cycle1TextureRectangleI4B320x240/Cycle1TextureRectangle16BPPI4B320X240.png
RDP/16BPP/Rectangle/TextureRectangle/Cycle1TextureRectangleI8B320x240/Cycle1TextureRectangle16BPPI8B320X240.N64
RDP/16BPP/Rectangle/TextureRectangle/Cycle1TextureRectangleI8B320x240/Cycle1TextureRectangle16BPPI8B320X240.png
RDP/16BPP/Rectangle/TextureRectangle/Cycle1TextureRectangleIA16B320x240/Cycle1TextureRectangle16BPPIA16B320X240.N64
RDP/16BPP/Rectangle/TextureRectangle/Cycle1TextureRectangleIA16B320x240/Cycle1TextureRectangle16BPPIA16B320X240.png
RDP/16BPP/Rectangle/TextureRectangle/Cycle1TextureRectangleIA4B320x240/Cycle1TextureRectangle16BPPIA4B320X240.N64
RDP/16BPP/Rectangle/TextureRectangle/Cycle1TextureRectangleIA4B320x240/Cycle1TextureRectangle16BPPIA4B320X240.png
RDP/16BPP/Rectangle/TextureRectangle/Cycle1TextureRectangleIA8B320x240/Cycle1TextureRectangle16BPPIA8B320X240.N64
RDP/16BPP/Rectangle/TextureRectangle/Cycle1TextureRectangleIA8B320x240/Cycle1TextureRectangle16BPPIA8B320X240.png
RDP/16BPP/Rectangle/TextureRectangle/Cycle1TextureRectangleRGBA16B320x240/Cycle1TextureRectangle16BPPRGBA16B320X240.N64
RDP/16BPP/Rectangle/TextureRectangle/Cycle1TextureRectangleRGBA16B320x240/Cycle1TextureRectangle16BPPRGBA16B320X240.png
RDP/16BPP/Rectangle/TextureRectangle/Cycle1TextureRectangleRGBA32B320x240/Cycle1TextureRectangle16BPPRGBA32B320X240.N64
RDP/16BPP/Rectangle/TextureRectangle/Cycle1TextureRectangleRGBA32B320x240/Cycle1TextureRectangle16BPPRGBA32B320X240.png
RDP/16BPP/Rectangle/TextureRectangle/Cycle1TextureRectangleYUV16B320x240/ConvertGFX/Texture16x16.png
RDP/16BPP/Rectangle/TextureRectangle/Cycle1TextureRectangleYUV16B320x240/ConvertGFX/Texture32x32.png
RDP/16BPP/Rectangle/TextureRectangle/Cycle1TextureRectangleYUV16B320x240/ConvertGFX/Texture8x8.png
RDP/16BPP/Rectangle/TextureRectangle/Cycle1TextureRectangleYUV16B320x240/Cycle1TextureRectangle16BPPYUV16B320X240.N64
RDP/16BPP/Rectangle/TextureRectangle/Cycle1TextureRectangleYUV16B320x240/Cycle1TextureRectangle16BPPYUV16B320X240.png
RDP/16BPP/Rectangle/TextureRectangle/TLUT/CopyTextureRectangleTLUTRGBA4B320x240/CopyTextureRectangle16BPPTLUTRGBA4B320X240.N64
RDP/16BPP/Rectangle/TextureRectangle/TLUT/CopyTextureRectangleTLUTRGBA4B320x240/CopyTextureRectangle16BPPTLUTRGBA4B320X240.png
RDP/16BPP/Rectangle/TextureRectangle/TLUT/CopyTextureRectangleTLUTRGBA8B320x240/CopyTextureRectangle16BPPTLUTRGBA8B320X240.N64
RDP/16BPP/Rectangle/TextureRectangle/TLUT/CopyTextureRectangleTLUTRGBA8B320x240/CopyTextureRectangle16BPPTLUTRGBA8B320X240.png
RDP/16BPP/Rectangle/TextureRectangle/TLUT/Cycle1TextureRectangleTLUTIA4B320x240/Cycle1TextureRectangle16BPPTLUTIA4B320X240.N64
RDP/16BPP/Rectangle/TextureRectangle/TLUT/Cycle1TextureRectangleTLUTIA4B320x240/Cycle1TextureRectangle16BPPTLUTIA4B320X240.png
RDP/16BPP/Rectangle/TextureRectangle/TLUT/Cycle1TextureRectangleTLUTIA8B320x240/Cycle1TextureRectangle16BPPTLUTIA8B320X240.N64
RDP/16BPP/Rectangle/TextureRectangle/TLUT/Cycle1TextureRectangleTLUTIA8B320x240/Cycle1TextureRectangle16BPPTLUTIA8B320X240.png
RDP/16BPP/Rectangle/TextureRectangle/TLUT/Cycle1TextureRectangleTLUTRGBA4B320x240/Cycle1TextureRectangle16BPPTLUTRGBA4B320X240.N64
RDP/16BPP/Rectangle/TextureRectangle/TLUT/Cycle1TextureRectangleTLUTRGBA4B320x240/Cycle1TextureRectangle16BPPTLUTRGBA4B320X240.png
RDP/16BPP/Rectangle/TextureRectangle/TLUT/Cycle1TextureRectangleTLUTRGBA8B320x240/Cycle1TextureRectangle16BPPTLUTRGBA8B320X240.N64
RDP/16BPP/Rectangle/TextureRectangle/TLUT/Cycle1TextureRectangleTLUTRGBA8B320x240/Cycle1TextureRectangle16BPPTLUTRGBA8B320X240.png
RDP/16BPP/SetPrimColor/SetPrimColor16BPP.N64
RDP/16BPP/SetPrimColor/SetPrimColor16BPP.png
RDP/16BPP/Triangle/Cube/FillTriangle320x240/CubeFillTriangle16BPP320X240.N64
RDP/16BPP/Triangle/Cube/FillTriangle320x240/CubeFillTriangle16BPP320X240.png
RDP/16BPP/Triangle/FillTriangle/Cycle1FillTriangle320x240/Cycle1FillTriangle16BPP320X240.N64
RDP/16BPP/Triangle/FillTriangle/Cycle1FillTriangle320x240/Cycle1FillTriangle16BPP320X240.png
RDP/16BPP/Triangle/FillTriangle/FillTriangle320x240/FillTriangle16BPP320X240.N64
RDP/16BPP/Triangle/FillTriangle/FillTriangle320x240/FillTriangle16BPP320X240.png
RDP/16BPP/Triangle/FillZBufferTriangle320x240/Cycle1FillZBufferTriangle16BPP320X240.N64
RDP/16BPP/Triangle/FillZBufferTriangle320x240/Cycle1FillZBufferTriangle16BPP320X240.png
RDP/16BPP/Triangle/Plot/FillTriangle/LeftMajorTriangle320x240/LeftMajorTriangle16BPP320X240.N64
RDP/16BPP/Triangle/Plot/FillTriangle/LeftMajorTriangle320x240/LeftMajorTriangle16BPP320X240.png
RDP/16BPP/Triangle/Plot/FillTriangle/RightMajorTriangle320x240/RightMajorTriangle16BPP320X240.N64
RDP/16BPP/Triangle/Plot/FillTriangle/RightMajorTriangle320x240/RightMajorTriangle16BPP320X240.png
RDP/16BPP/Triangle/Rotate/FillTriangle/LeftMajorTriangle320x240/RotateLeftMajorTriangle16BPP320X240.N64
RDP/16BPP/Triangle/Rotate/FillTriangle/LeftMajorTriangle320x240/RotateLeftMajorTriangle16BPP320X240.png
RDP/16BPP/Triangle/Rotate/FillTriangle/RightMajorTriangle320x240/RotateRightMajorTriangle16BPP320X240.N64
RDP/16BPP/Triangle/Rotate/FillTriangle/RightMajorTriangle320x240/RotateRightMajorTriangle16BPP320X240.png
RDP/16BPP/Triangle/ShadeTriangle320x240/Cycle1ShadeTriangle16BPP320X240.N64
RDP/16BPP/Triangle/ShadeTriangle320x240/Cycle1ShadeTriangle16BPP320X240.png
RDP/16BPP/Triangle/TextureTriangle/CopyTextureTriangleRGBA16B320x240/CopyTextureTriangle16BPPRGBA16B320X240.N64
RDP/16BPP/Triangle/TextureTriangle/CopyTextureTriangleRGBA16B320x240/CopyTextureTriangle16BPPRGBA16B320X240.png
RDP/16BPP/Triangle/TextureTriangle/Cycle1TextureTriangleI4B320x240/Cycle1TextureTriangle16BPPI4B320X240.N64
RDP/16BPP/Triangle/TextureTriangle/Cycle1TextureTriangleI4B320x240/Cycle1TextureTriangle16BPPI4B320X240.png
RDP/16BPP/Triangle/TextureTriangle/Cycle1TextureTriangleI8B320x240/Cycle1TextureTriangle16BPPI8B320X240.N64
RDP/16BPP/Triangle/TextureTriangle/Cycle1TextureTriangleI8B320x240/Cycle1TextureTriangle16BPPI8B320X240.png
RDP/16BPP/Triangle/TextureTriangle/Cycle1TextureTriangleIA16B320x240/Cycle1TextureTriangle16BPPIA16B320X240.N64
RDP/16BPP/Triangle/TextureTriangle/Cycle1TextureTriangleIA16B320x240/Cycle1TextureTriangle16BPPIA16B320X240.png
RDP/16BPP/Triangle/TextureTriangle/Cycle1TextureTriangleIA4B320x240/Cycle1TextureTriangle16BPPIA4B320X240.N64
RDP/16BPP/Triangle/TextureTriangle/Cycle1TextureTriangleIA4B320x240/Cycle1TextureTriangle16BPPIA4B320X240.png
RDP/16BPP/Triangle/TextureTriangle/Cycle1TextureTriangleIA8B320x240/Cycle1TextureTriangle16BPPIA8B320X240.N64
RDP/16BPP/Triangle/TextureTriangle/Cycle1TextureTriangleIA8B320x240/Cycle1TextureTriangle16BPPIA8B320X240.png
RDP/16BPP/Triangle/TextureTriangle/Cycle1TextureTriangleRGBA16B320x240/Cycle1TextureTriangle16BPPRGBA16B320X240.N64
RDP/16BPP/Triangle/TextureTriangle/Cycle1TextureTriangleRGBA16B320x240/Cycle1TextureTriangle16BPPRGBA16B320X240.png
RDP/16BPP/Triangle/TextureTriangle/Cycle1TextureTriangleRGBA32B320x240/Cycle1TextureTriangle16BPPRGBA32B320X240.N64
RDP/16BPP/Triangle/TextureTriangle/Cycle1TextureTriangleRGBA32B320x240/Cycle1TextureTriangle16BPPRGBA32B320X240.png
RDP/16BPP/Triangle/TextureTriangle/Cycle1TextureTriangleYUV16B320x240/ConvertGFX/Texture16x16.png
RDP/16BPP/Triangle/TextureTriangle/Cycle1TextureTriangleYUV16B320x240/ConvertGFX/Texture32x32.png
RDP/16BPP/Triangle/TextureTriangle/Cycle1TextureTriangleYUV16B320x240/ConvertGFX/Texture8x8.png
RDP/16BPP/Triangle/TextureTriangle/Cycle1TextureTriangleYUV16B320x240/Cycle1TextureTriangle16BPPYUV16B320X240.N64
RDP/16BPP/Triangle/TextureTriangle/Cycle1TextureTriangleYUV16B320x240/Cycle1TextureTriangle16BPPYUV16B320X240.png
RDP/16BPP/Triangle/TextureTriangle/TLUT/CopyTextureTriangleTLUTRGBA4B320x240/CopyTextureTriangle16BPPTLUTRGBA4B320X240.N64
RDP/16BPP/Triangle/TextureTriangle/TLUT/CopyTextureTriangleTLUTRGBA4B320x240/CopyTextureTriangle16BPPTLUTRGBA4B320X240.png
RDP/16BPP/Triangle/TextureTriangle/TLUT/CopyTextureTriangleTLUTRGBA8B320x240/CopyTextureTriangle16BPPTLUTRGBA8B320X240.N64
RDP/16BPP/Triangle/TextureTriangle/TLUT/CopyTextureTriangleTLUTRGBA8B320x240/CopyTextureTriangle16BPPTLUTRGBA8B320X240.png
RDP/16BPP/Triangle/TextureTriangle/TLUT/Cycle1TextureTriangleTLUTIA4B320x240/Cycle1TextureTriangle16BPPTLUTIA4B320X240.N64
RDP/16BPP/Triangle/TextureTriangle/TLUT/Cycle1TextureTriangleTLUTIA4B320x240/Cycle1TextureTriangle16BPPTLUTIA4B320X240.png
RDP/16BPP/Triangle/TextureTriangle/TLUT/Cycle1TextureTriangleTLUTIA8B320x240/Cycle1TextureTriangle16BPPTLUTIA8B320X240.N64
RDP/16BPP/Triangle/TextureTriangle/TLUT/Cycle1TextureTriangleTLUTIA8B320x240/Cycle1TextureTriangle16BPPTLUTIA8B320X240.png
RDP/16BPP/Triangle/TextureTriangle/TLUT/Cycle1TextureTriangleTLUTRGBA4B320x240/Cycle1TextureTriangle16BPPTLUTRGBA4B320X240.N64
RDP/16BPP/Triangle/TextureTriangle/TLUT/Cycle1TextureTriangleTLUTRGBA4B320x240/Cycle1TextureTriangle16BPPTLUTRGBA4B320X240.png
RDP/16BPP/Triangle/TextureTriangle/TLUT/Cycle1TextureTriangleTLUTRGBA8B320x240/Cycle1TextureTriangle16BPPTLUTRGBA8B320X240.N64
RDP/16BPP/Triangle/TextureTriangle/TLUT/Cycle1TextureTriangleTLUTRGBA8B320x240/Cycle1TextureTriangle16BPPTLUTRGBA8B320X240.png
RDP/32BPP/Line/FillLine/Cycle1FillLine320x240/Cycle1FillLine32BPP320X240.N64
RDP/32BPP/Line/FillLine/Cycle1FillLine320x240/Cycle1FillLine32BPP320X240.png
RDP/32BPP/Line/FillLine/FillLine320x240/FillLine32BPP320X240.N64
RDP/32BPP/Line/FillLine/FillLine320x240/FillLine32BPP320X240.png
RDP/32BPP/Line/Plot/FillLine/PlotFillLine32BPP320X240.N64
RDP/32BPP/Line/Plot/FillLine/PlotFillLine32BPP320X240.png
RDP/32BPP/Line/Rotate/FillLine/RotateFillLine32BPP320X240.N64
RDP/32BPP/Line/Rotate/FillLine/RotateFillLine32BPP320X240.png
RDP/32BPP/Rectangle/FillRectangle/Cycle1FillRectangle320x240/Cycle1FillRectangle32BPP320X240.N64
RDP/32BPP/Rectangle/FillRectangle/Cycle1FillRectangle320x240/Cycle1FillRectangle32BPP320X240.png
RDP/32BPP/Rectangle/FillRectangle/FillRectangle320x240/FillRectangle32BPP320X240.N64
RDP/32BPP/Rectangle/FillRectangle/FillRectangle320x240/FillRectangle32BPP320X240.png
RDP/32BPP/Rectangle/FillZBufferRectangle320x240/Cycle1FillZBufferRectangle32BPP320X240.N64
RDP/32BPP/Rectangle/FillZBufferRectangle320x240/Cycle1FillZBufferRectangle32BPP320X240.png
RDP/32BPP/Rectangle/TextureRectangle/Cycle1TextureRectangleI4B320x240/Cycle1TextureRectangle32BPPI4B320X240.N64
RDP/32BPP/Rectangle/TextureRectangle/Cycle1TextureRectangleI4B320x240/Cycle1TextureRectangle32BPPI4B320X240.png
RDP/32BPP/Rectangle/TextureRectangle/Cycle1TextureRectangleI8B320x240/Cycle1TextureRectangle32BPPI8B320X240.N64
RDP/32BPP/Rectangle/TextureRectangle/Cycle1TextureRectangleI8B320x240/Cycle1TextureRectangle32BPPI8B320X240.png
RDP/32BPP/Rectangle/TextureRectangle/Cycle1TextureRectangleIA16B320x240/Cycle1TextureRectangle32BPPIA16B320X240.N64
RDP/32BPP/Rectangle/TextureRectangle/Cycle1TextureRectangleIA16B320x240/Cycle1TextureRectangle32BPPIA16B320X240.png
RDP/32BPP/Rectangle/TextureRectangle/Cycle1TextureRectangleIA4B320x240/Cycle1TextureRectangle32BPPIA4B320X240.N64
RDP/32BPP/Rectangle/TextureRectangle/Cycle1TextureRectangleIA4B320x240/Cycle1TextureRectangle32BPPIA4B320X240.png
RDP/32BPP/Rectangle/TextureRectangle/Cycle1TextureRectangleIA8B320x240/Cycle1TextureRectangle32BPPIA8B320X240.N64
RDP/32BPP/Rectangle/TextureRectangle/Cycle1TextureRectangleIA8B320x240/Cycle1TextureRectangle32BPPIA8B320X240.png
RDP/32BPP/Rectangle/TextureRectangle/Cycle1TextureRectangleRGBA16B320x240/Cycle1TextureRectangle32BPPRGBA16B320X240.N64
RDP/32BPP/Rectangle/TextureRectangle/Cycle1TextureRectangleRGBA16B320x240/Cycle1TextureRectangle32BPPRGBA16B320X240.png
RDP/32BPP/Rectangle/TextureRectangle/Cycle1TextureRectangleRGBA32B320x240/Cycle1TextureRectangle32BPPRGBA32B320X240.N64
RDP/32BPP/Rectangle/TextureRectangle/Cycle1TextureRectangleRGBA32B320x240/Cycle1TextureRectangle32BPPRGBA32B320X240.png
RDP/32BPP/Rectangle/TextureRectangle/Cycle1TextureRectangleYUV16B320x240/ConvertGFX/Texture16x16.png
RDP/32BPP/Rectangle/TextureRectangle/Cycle1TextureRectangleYUV16B320x240/ConvertGFX/Texture32x32.png
RDP/32BPP/Rectangle/TextureRectangle/Cycle1TextureRectangleYUV16B320x240/ConvertGFX/Texture8x8.png
RDP/32BPP/Rectangle/TextureRectangle/Cycle1TextureRectangleYUV16B320x240/Cycle1TextureRectangle32BPPYUV16B320X240.N64
RDP/32BPP/Rectangle/TextureRectangle/Cycle1TextureRectangleYUV16B320x240/Cycle1TextureRectangle32BPPYUV16B320X240.png
RDP/32BPP/Rectangle/TextureRectangle/TLUT/Cycle1TextureRectangleTLUTIA4B320x240/Cycle1TextureRectangle32BPPTLUTIA4B320X240.N64
RDP/32BPP/Rectangle/TextureRectangle/TLUT/Cycle1TextureRectangleTLUTIA4B320x240/Cycle1TextureRectangle32BPPTLUTIA4B320X240.png
RDP/32BPP/Rectangle/TextureRectangle/TLUT/Cycle1TextureRectangleTLUTIA8B320x240/Cycle1TextureRectangle32BPPTLUTIA8B320X240.N64
RDP/32BPP/Rectangle/TextureRectangle/TLUT/Cycle1TextureRectangleTLUTIA8B320x240/Cycle1TextureRectangle32BPPTLUTIA8B320X240.png
RDP/32BPP/Rectangle/TextureRectangle/TLUT/Cycle1TextureRectangleTLUTRGBA4B320x240/Cycle1TextureRectangle32BPPTLUTRGBA4B320X240.N64
RDP/32BPP/Rectangle/TextureRectangle/TLUT/Cycle1TextureRectangleTLUTRGBA4B320x240/Cycle1TextureRectangle32BPPTLUTRGBA4B320X240.png
RDP/32BPP/Rectangle/TextureRectangle/TLUT/Cycle1TextureRectangleTLUTRGBA8B320x240/Cycle1TextureRectangle32BPPTLUTRGBA8B320X240.N64
RDP/32BPP/Rectangle/TextureRectangle/TLUT/Cycle1TextureRectangleTLUTRGBA8B320x240/Cycle1TextureRectangle32BPPTLUTRGBA8B320X240.png
RDP/32BPP/SetPrimColor/SetPrimColor32BPP.N64
RDP/32BPP/SetPrimColor/SetPrimColor32BPP.png
RDP/32BPP/Triangle/Cube/FillTriangle320x240/CubeFillTriangle32BPP320X240.N64
RDP/32BPP/Triangle/Cube/FillTriangle320x240/CubeFillTriangle32BPP320X240.png
RDP/32BPP/Triangle/FillTriangle/Cycle1FillTriangle320x240/Cycle1FillTriangle32BPP320X240.N64
RDP/32BPP/Triangle/FillTriangle/Cycle1FillTriangle320x240/Cycle1FillTriangle32BPP320X240.png
RDP/32BPP/Triangle/FillTriangle/FillTriangle320x240/FillTriangle32BPP320X240.N64
RDP/32BPP/Triangle/FillTriangle/FillTriangle320x240/FillTriangle32BPP320X240.png
RDP/32BPP/Triangle/FillZBufferTriangle320x240/Cycle1FillZBufferTriangle32BPP320X240.N64
RDP/32BPP/Triangle/FillZBufferTriangle320x240/Cycle1FillZBufferTriangle32BPP320X240.png
RDP/32BPP/Triangle/Plot/FillTriangle/LeftMajorTriangle320x240/LeftMajorTriangle32BPP320X240.N64
RDP/32BPP/Triangle/Plot/FillTriangle/LeftMajorTriangle320x240/LeftMajorTriangle32BPP320X240.png
RDP/32BPP/Triangle/Plot/FillTriangle/RightMajorTriangle320x240/RightMajorTriangle32BPP320X240.N64
RDP/32BPP/Triangle/Plot/FillTriangle/RightMajorTriangle320x240/RightMajorTriangle32BPP320X240.png
RDP/32BPP/Triangle/Rotate/FillTriangle/LeftMajorTriangle320x240/RotateLeftMajorTriangle32BPP320X240.N64
RDP/32BPP/Triangle/Rotate/FillTriangle/LeftMajorTriangle320x240/RotateLeftMajorTriangle32BPP320X240.png
RDP/32BPP/Triangle/Rotate/FillTriangle/RightMajorTriangle320x240/RotateRightMajorTriangle32BPP320X240.N64
RDP/32BPP/Triangle/Rotate/FillTriangle/RightMajorTriangle320x240/RotateRightMajorTriangle32BPP320X240.png
RDP/32BPP/Triangle/ShadeTriangle320x240/Cycle1ShadeTriangle32BPP320X240.N64
RDP/32BPP/Triangle/ShadeTriangle320x240/Cycle1ShadeTriangle32BPP320X240.png
RDP/32BPP/Triangle/TextureTriangle/Cycle1TextureTriangleI4B320x240/Cycle1TextureTriangle32BPPI4B320X240.N64
RDP/32BPP/Triangle/TextureTriangle/Cycle1TextureTriangleI4B320x240/Cycle1TextureTriangle32BPPI4B320X240.png
RDP/32BPP/Triangle/TextureTriangle/Cycle1TextureTriangleI8B320x240/Cycle1TextureTriangle32BPPI8B320X240.N64
RDP/32BPP/Triangle/TextureTriangle/Cycle1TextureTriangleI8B320x240/Cycle1TextureTriangle32BPPI8B320X240.png
RDP/32BPP/Triangle/TextureTriangle/Cycle1TextureTriangleIA16B320x240/Cycle1TextureTriangle32BPPIA16B320X240.N64
RDP/32BPP/Triangle/TextureTriangle/Cycle1TextureTriangleIA16B320x240/Cycle1TextureTriangle32BPPIA16B320X240.png
RDP/32BPP/Triangle/TextureTriangle/Cycle1TextureTriangleIA4B320x240/Cycle1TextureTriangle32BPPIA4B320X240.N64
RDP/32BPP/Triangle/TextureTriangle/Cycle1TextureTriangleIA4B320x240/Cycle1TextureTriangle32BPPIA4B320X240.png
RDP/32BPP/Triangle/TextureTriangle/Cycle1TextureTriangleIA8B320x240/Cycle1TextureTriangle32BPPIA8B320X240.N64
RDP/32BPP/Triangle/TextureTriangle/Cycle1TextureTriangleIA8B320x240/Cycle1TextureTriangle32BPPIA8B320X240.png
RDP/32BPP/Triangle/TextureTriangle/Cycle1TextureTriangleRGBA16B320x240/Cycle1TextureTriangle32BPPRGBA16B320X240.N64
RDP/32BPP/Triangle/TextureTriangle/Cycle1TextureTriangleRGBA16B320x240/Cycle1TextureTriangle32BPPRGBA16B320X240.png
RDP/32BPP/Triangle/TextureTriangle/Cycle1TextureTriangleRGBA32B320x240/Cycle1TextureTriangle32BPPRGBA32B320X240.N64
RDP/32BPP/Triangle/TextureTriangle/Cycle1TextureTriangleRGBA32B320x240/Cycle1TextureTriangle32BPPRGBA32B320X240.png
RDP/32BPP/Triangle/TextureTriangle/Cycle1TextureTriangleYUV16B320x240/ConvertGFX/Texture16x16.png
RDP/32BPP/Triangle/TextureTriangle/Cycle1TextureTriangleYUV16B320x240/ConvertGFX/Texture32x32.png
RDP/32BPP/Triangle/TextureTriangle/Cycle1TextureTriangleYUV16B320x240/ConvertGFX/Texture8x8.png
RDP/32BPP/Triangle/TextureTriangle/Cycle1TextureTriangleYUV16B320x240/Cycle1TextureTriangle32BPPYUV16B320X240.N64
RDP/32BPP/Triangle/TextureTriangle/Cycle1TextureTriangleYUV16B320x240/Cycle1TextureTriangle32BPPYUV16B320X240.png
RDP/32BPP/Triangle/TextureTriangle/TLUT/Cycle1TextureTriangleTLUTIA4B320x240/Cycle1TextureTriangle32BPPTLUTIA4B320X240.N64
RDP/32BPP/Triangle/TextureTriangle/TLUT/Cycle1TextureTriangleTLUTIA4B320x240/Cycle1TextureTriangle32BPPTLUTIA4B320X240.png
RDP/32BPP/Triangle/TextureTriangle/TLUT/Cycle1TextureTriangleTLUTIA8B320x240/Cycle1TextureTriangle32BPPTLUTIA8B320X240.N64
RDP/32BPP/Triangle/TextureTriangle/TLUT/Cycle1TextureTriangleTLUTIA8B320x240/Cycle1TextureTriangle32BPPTLUTIA8B320X240.png
RDP/32BPP/Triangle/TextureTriangle/TLUT/Cycle1TextureTriangleTLUTRGBA4B320x240/Cycle1TextureTriangle32BPPTLUTRGBA4B320X240.N64
RDP/32BPP/Triangle/TextureTriangle/TLUT/Cycle1TextureTriangleTLUTRGBA4B320x240/Cycle1TextureTriangle32BPPTLUTRGBA4B320X240.png
RDP/32BPP/Triangle/TextureTriangle/TLUT/Cycle1TextureTriangleTLUTRGBA8B320x240/Cycle1TextureTriangle32BPPTLUTRGBA8B320X240.N64
RDP/32BPP/Triangle/TextureTriangle/TLUT/Cycle1TextureTriangleTLUTRGBA8B320x240/Cycle1TextureTriangle32BPPTLUTRGBA8B320X240.png
RDP/8BPP/Rectangle/TextureRectangle/TLUT/InternalPalette/InternalPalette.N64
RDP/8BPP/Rectangle/TextureRectangle/TLUT/InternalPalette/InternalPalette.png
RDP/AlphaCompare/AlphaCompare.N64
RDP/AlphaCompare/AlphaCompare.png
RDP/AlphaCoverage/AlphaCoverage.N64
RDP/AlphaCoverage/AlphaCoverage.png
RDP/AlphaCoverage/Description.png
RDP/CombinerLongTailConstants/CombinerLongTailConstants.N64
RDP/CombinerLongTailConstants/CombinerLongTailConstants.png
RDP/CombinerOverflow/CombinerOverflow.N64
RDP/CombinerOverflow/CombinerOverflow.png
RDP/LoadTLUT/LoadTLUT_b16_b16.N64
RDP/LoadTLUT/LoadTLUT_b16_b16.png
RDP/LoadTLUT/LoadTLUT_b16_b32.N64
RDP/LoadTLUT/LoadTLUT_b16_b32.png
RDP/LoadTLUT/LoadTLUT_b16_b4.N64
RDP/LoadTLUT/LoadTLUT_b16_b4.png
RDP/LoadTLUT/LoadTLUT_b16_b8.N64
RDP/LoadTLUT/LoadTLUT_b16_b8.png
RDP/LoadTLUT/LoadTLUT_b16_b8_uls16.N64
RDP/LoadTLUT/LoadTLUT_b16_b8_uls16.png
RDP/LoadTLUT/LoadTLUT_b16_overflow.N64
RDP/LoadTLUT/LoadTLUT_b16_overflow.png
RDP/LoadTLUT/LoadTLUT_b32_b16.N64
RDP/LoadTLUT/LoadTLUT_b32_b16.png
RDP/LoadTLUT/LoadTLUT_b32_b32.N64
RDP/LoadTLUT/LoadTLUT_b32_b32.png
RDP/LoadTLUT/LoadTLUT_b32_b4.N64
RDP/LoadTLUT/LoadTLUT_b32_b4.png
RDP/LoadTLUT/LoadTLUT_b32_b8.N64
RDP/LoadTLUT/LoadTLUT_b32_b8.png
RDP/LoadTLUT/LoadTLUT_b8_b16.N64
RDP/LoadTLUT/LoadTLUT_b8_b16.png
RDP/LoadTLUT/LoadTLUT_b8_b32.N64
RDP/LoadTLUT/LoadTLUT_b8_b32.png
RDP/LoadTLUT/LoadTLUT_b8_b4.N64
RDP/LoadTLUT/LoadTLUT_b8_b4.png
RDP/LoadTLUT/LoadTLUT_b8_b8.N64
RDP/LoadTLUT/LoadTLUT_b8_b8.png
RDP/RDPModeInput/RDPModeInput.N64
RDP/RDPModeInput/RDPModeInput.png
RDP/RDPTex0And1/RDPTex0And1.N64
RDP/RDPTex0And1/RDPTex0And1.png
RDP/TEXRECT_Palette/TEXRECT_Palette.N64
RDP/TEXRECT_Palette/TEXRECT_Palette.png
RDP/TextureCoordinates/TextureCoordinates.N64
RDP/TextureCoordinates/TextureCoordinates.png
RDP/TextureCoordinates1/TextureCoordinates1.N64
RDP/TextureCoordinates1/TextureCoordinates1.png
RDP/TextureCoordinates1b/TextureCoordinates1b.N64
RDP/TextureCoordinates1b/TextureCoordinates1b.png
RDP/TextureCoordinates2/TextureCoordinates2.N64
RDP/TextureCoordinates2/TextureCoordinates2.png
RDP/TextureCoordinates2b/TextureCoordinates2b.N64
RDP/TextureCoordinates2b/TextureCoordinates2b.png
RDP/TexturesMaskShiftMirror/TexturesMaskCMShiftT0_1.N64
RDP/TexturesMaskShiftMirror/TexturesMaskCMShiftT0_1.png
RDP/TexturesMaskShiftMirror/TexturesMaskCMShiftT0_2.N64
RDP/TexturesMaskShiftMirror/TexturesMaskCMShiftT0_2.png
RDP/TexturesMaskShiftMirror/TexturesMaskCMShiftT0_3.N64
RDP/TexturesMaskShiftMirror/TexturesMaskCMShiftT0_3.png
RDP/TexturesMaskShiftMirror/TexturesMaskCMShiftT0_4.N64
RDP/TexturesMaskShiftMirror/TexturesMaskCMShiftT0_4.png
RDP/TexturesMaskShiftMirror/TexturesMaskCMShiftT15_1.N64
RDP/TexturesMaskShiftMirror/TexturesMaskCMShiftT15_1.png
RDP/TexturesMaskShiftMirror/TexturesMaskCMShiftT15_2.N64
RDP/TexturesMaskShiftMirror/TexturesMaskCMShiftT15_2.png
RDP/TexturesMaskShiftMirror/TexturesMaskCMShiftT15_3.N64
RDP/TexturesMaskShiftMirror/TexturesMaskCMShiftT15_3.png
RDP/TexturesMaskShiftMirror/TexturesMaskCMShiftT15_4.N64
RDP/TexturesMaskShiftMirror/TexturesMaskCMShiftT15_4.png
RDP/TexturesMaskShiftMirror/TexturesMaskCMShiftT1_1.N64
RDP/TexturesMaskShiftMirror/TexturesMaskCMShiftT1_1.png
RDP/TexturesMaskShiftMirror/TexturesMaskCMShiftT1_2.N64
RDP/TexturesMaskShiftMirror/TexturesMaskCMShiftT1_2.png
RDP/TexturesMaskShiftMirror/TexturesMaskCMShiftT1_3.N64
RDP/TexturesMaskShiftMirror/TexturesMaskCMShiftT1_3.png
RDP/TexturesMaskShiftMirror/TexturesMaskCMShiftT1_4.N64
RDP/TexturesMaskShiftMirror/TexturesMaskCMShiftT1_4.png
RDPTest/CPU/RDPTestCPU.N64
RDPTest/CPU/RDPTestCPU.png
RDPTest/RSP/RDPTestRSP.N64
RDPTest/RSP/RDPTestRSP.png
RSPTest/CP2/LOADSTORE/LTV/RSPCP2LTV.N64
RSPTest/CP2/LOADSTORE/LTV/RSPCP2LTV.png
RSPTest/CP2/LOADSTORE/LWV/RSPCP2LWV.N64
RSPTest/CP2/LOADSTORE/LWV/RSPCP2LWV.png
RSPTest/CP2/LOADSTORE/TransposeMatrix/RSPTransposeMatrix.N64
RSPTest/CP2/LOADSTORE/TransposeMatrix/RSPTransposeMatrix.png
RSPTest/CP2/LOADSTORE/TransposeMatrixVMOV/RSPTransposeMatrixVMOV.N64
RSPTest/CP2/LOADSTORE/TransposeMatrixVMOV/RSPTransposeMatrixVMOV.png
RSPTest/CP2/RESERVED/V056/RSPCP2V056.N64
RSPTest/CP2/RESERVED/V056/RSPCP2V056.png
RSPTest/CP2/RESERVED/V073/RSPCP2V073.N64
RSPTest/CP2/RESERVED/V073/RSPCP2V073.png
RSPTest/CP2/RESERVED/VACC/RSPCP2VACC.N64
RSPTest/CP2/RESERVED/VACC/RSPCP2VACC.png
RSPTest/CP2/RESERVED/VADDB/RSPCP2VADDB.N64
RSPTest/CP2/RESERVED/VADDB/RSPCP2VADDB.png
RSPTest/CP2/RESERVED/VEXTN/RSPCP2VEXTN.N64
RSPTest/CP2/RESERVED/VEXTN/RSPCP2VEXTN.png
RSPTest/CP2/RESERVED/VEXTQ/RSPCP2VEXTQ.N64
RSPTest/CP2/RESERVED/VEXTQ/RSPCP2VEXTQ.png
RSPTest/CP2/RESERVED/VEXTT/RSPCP2VEXTT.N64
RSPTest/CP2/RESERVED/VEXTT/RSPCP2VEXTT.png
RSPTest/CP2/RESERVED/VMULQ/RSPCP2VMULQ.N64
RSPTest/CP2/RESERVED/VMULQ/RSPCP2VMULQ.png
RSPTest/CP2/RESERVED/VRNDP/RSPCP2VRNDP.N64
RSPTest/CP2/RESERVED/VRNDP/RSPCP2VRNDP.png
RSPTest/CP2/RESERVED/VSAC/RSPCP2VSAC.N64
RSPTest/CP2/RESERVED/VSAC/RSPCP2VSAC.png
RSPTest/CP2/RESERVED/VSUBB/RSPCP2VSUBB.N64
RSPTest/CP2/RESERVED/VSUBB/RSPCP2VSUBB.png
RSPTest/CP2/RESERVED/VSUT/RSPCP2VSUT.N64
RSPTest/CP2/RESERVED/VSUT/RSPCP2VSUT.png
RSPTest/CP2/SORT/RSPSORT.N64
RSPTest/CP2/SORT/RSPSORT.png
RSPTest/CP2/VABS/RSPCP2VABS.N64
RSPTest/CP2/VABS/RSPCP2VABS.png
RSPTest/CP2/VADD/RSPCP2VADD.N64
RSPTest/CP2/VADD/RSPCP2VADD.png
RSPTest/CP2/VAND/RSPCP2VAND.N64
RSPTest/CP2/VAND/RSPCP2VAND.png
RSPTest/CP2/VCL/RSPCP2VCL.N64
RSPTest/CP2/VCL/RSPCP2VCL.png
RSPTest/CP2/VCR/RSPCP2VCR.N64
RSPTest/CP2/VCR/RSPCP2VCR.png
RSPTest/CP2/VEQ/RSPCP2VEQ.N64
RSPTest/CP2/VEQ/RSPCP2VEQ.png
RSPTest/CP2/VLT/RSPCP2VLT.N64
RSPTest/CP2/VLT/RSPCP2VLT.png
RSPTest/CP2/VMACF/RSPCP2VMACF.N64
RSPTest/CP2/VMACF/RSPCP2VMACF.png
RSPTest/CP2/VMADL/RSPCP2VMADL.N64
RSPTest/CP2/VMADL/RSPCP2VMADL.png
RSPTest/CP2/VMADN/RSPCP2VMADN.N64
RSPTest/CP2/VMADN/RSPCP2VMADN.png
RSPTest/CP2/VMUDL/RSPCP2VMUDL.N64
RSPTest/CP2/VMUDL/RSPCP2VMUDL.png
RSPTest/CP2/VMUDN/RSPCP2VMUDN.N64
RSPTest/CP2/VMUDN/RSPCP2VMUDN.png
RSPTest/CP2/VMULF/RSPCP2VMULF.N64
RSPTest/CP2/VMULF/RSPCP2VMULF.png
RSPTest/CP2/VNOP/RSPCP2VNOP.N64
RSPTest/CP2/VNOP/RSPCP2VNOP.png
RSPTest/CP2/VOR/RSPCP2VOR.N64
RSPTest/CP2/VOR/RSPCP2VOR.png
RSPTest/CP2/VRCP/RSPCP2VRCP.N64
RSPTest/CP2/VRCP/RSPCP2VRCP.png
RSPTest/CP2/VRCPH/RSPCP2VRCPH.N64
RSPTest/CP2/VRCPH/RSPCP2VRCPH.png
RSPTest/CP2/VRCPL/RSPCP2VRCPL.N64
RSPTest/CP2/VRCPL/RSPCP2VRCPL.png
RSPTest/CP2/VSAR/RSPCP2VSAR.N64
RSPTest/CP2/VSAR/RSPCP2VSAR.png
RSPTest/CP2/VSUB/RSPCP2VSUB.N64
RSPTest/CP2/VSUB/RSPCP2VSUB.png
RSPTest/CP2/VXOR/RSPCP2VXOR.N64
RSPTest/CP2/VXOR/RSPCP2VXOR.png
RSPTest/CPU/ADD/RSPCPUADD.N64
RSPTest/CPU/ADD/RSPCPUADD.png
RSPTest/CPU/ADDU/RSPCPUADDU.N64
RSPTest/CPU/ADDU/RSPCPUADDU.png
RSPTest/CPU/AND/RSPCPUAND.N64
RSPTest/CPU/AND/RSPCPUAND.png
RSPTest/CPU/NOR/RSPCPUNOR.N64
RSPTest/CPU/NOR/RSPCPUNOR.png
RSPTest/CPU/OR/RSPCPUOR.N64
RSPTest/CPU/OR/RSPCPUOR.png
RSPTest/CPU/SHIFT/SLL/RSPCPUSLL.N64
RSPTest/CPU/SHIFT/SLL/RSPCPUSLL.png
RSPTest/CPU/SHIFT/SLLV/RSPCPUSLLV.N64
RSPTest/CPU/SHIFT/SLLV/RSPCPUSLLV.png
RSPTest/CPU/SHIFT/SRA/RSPCPUSRA.N64
RSPTest/CPU/SHIFT/SRA/RSPCPUSRA.png
RSPTest/CPU/SHIFT/SRAV/RSPCPUSRAV.N64
RSPTest/CPU/SHIFT/SRAV/RSPCPUSRAV.png
RSPTest/CPU/SHIFT/SRL/RSPCPUSRL.N64
RSPTest/CPU/SHIFT/SRL/RSPCPUSRL.png
RSPTest/CPU/SHIFT/SRLV/RSPCPUSRLV.N64
RSPTest/CPU/SHIFT/SRLV/RSPCPUSRLV.png
RSPTest/CPU/SUB/RSPCPUSUB.N64
RSPTest/CPU/SUB/RSPCPUSUB.png
RSPTest/CPU/SUBU/RSPCPUSUBU.N64
RSPTest/CPU/SUBU/RSPCPUSUBU.png
RSPTest/CPU/XOR/RSPCPUXOR.N64
RSPTest/CPU/XOR/RSPCPUXOR.png
RSPTest/DMAAlignment-SP/DMAAlignment-SP-FROM.N64
RSPTest/DMAAlignment-SP/DMAAlignment-SP-FROM.png
RSPTest/DMAAlignment-SP/DMAAlignment-SP-TO.N64
RSPTest/DMAAlignment-SP/DMAAlignment-SP-TO.png
RSPTest/MEM/IMEM/RSPIMEM.N64
RSPTest/MEM/IMEM/RSPIMEM.png
RSPTest/XBUS/RSPXBUSRDP.N64
RSPTest/XBUS/RSPXBUSRDP.png
LIST
    from n64 PeterLemon/N64 7085543e4a19d8c539fc9e0a4d2869e788b4ed4b
}

# Master System and Game Gear: FluBBa's VDP test, sverx's SMS Test Suite, and
# the start of each file of SingleStepTests' Z80 suite, about 15 tests of its
# 1000 for every opcode.
fetch_sms() {
    sms=test-roms/sms
    # The Internet Archive's copy: smspower.org, which has it, refuses GitHub's runners.
    get $sms/vdptest.zip "https://web.archive.org/web/20251228081807id_/https://www.smspower.org/uploads/Homebrew/SMSVDPTest-SMS-1.31.zip"
    get $sms/SMSTestSuite.sms "https://github.com/sverx/SMSTestSuite/releases/download/v0.38/SMSTestSuite.sms"
    sha256sum --quiet -c <<EOF
6b8f113e54c084d542ae2f87951451724b4dfa85eae95f3b9a5121e6b1bd1179  $sms/vdptest.zip
edbe62071e94cbd10faa51f9035159f36b1b2fae8e3e4bec2a0f20848d877ebb  $sms/SMSTestSuite.sms
EOF
    unzip -q -o -j $sms/vdptest.zip VDPTEST.sms -d $sms
    # It gives no licence: this says whose it is.
    unzip -q -o -j $sms/vdptest.zip VDPTest-ReadMe.txt -d $sms/licences
    rm $sms/vdptest.zip
    suite=https://raw.githubusercontent.com/SingleStepTests/z80/ebe1875d48f374bcfd4b505d8eb8ee751568b5f7/v1
    {
        printf '%02x\n' {0..255} | grep -v '^\(cb\|dd\|ed\|fd\)$'
        printf 'ed %02x\n' {64..127} {160..163} {168..171} {176..179} {184..187}
        printf '%s\n' cb\ {{0..9},{a..f}}{{0..9},{a..f}}
        printf '%s\n' {dd,fd}\ {{0..9},{a..f}}{{0..9},{a..f}} | grep -v ' \(cb\|dd\|ed\|fd\)$'
        printf '%s\n' {dd,fd}\ cb\ __\ {{0..9},{a..f}}{{0..9},{a..f}}
    } | while IFS= read -r f; do
        printf 'url = "%s/%s.json"\noutput = "%s/z80/%s.json"\n' "$suite" "${f// /%20}" "$sms" "${f// /_}"
    done | curl -fsSL --retry 6 --create-dirs --parallel --parallel-max 16 --fail-early \
        --range 0-24575 -K -
    from sms sverx/SMSTestSuite v0.38 none
    from sms SingleStepTests/z80 ebe1875d48f374bcfd4b505d8eb8ee751568b5f7
}

# Mega Drive: the first 128 KiB of each of SingleStepTests' files for the 68000,
# a few hundred tests of each instruction.
fetch_genesis() {
    genesis=test-roms/genesis
    tests=https://raw.githubusercontent.com/SingleStepTests/m68000/64b253116a3de04aaac4346c43680960dc9b67e5/v1
    for t in \
        ABCD ADD.b ADD.l ADD.w ADDA.l ADDA.w ADDX.b ADDX.l ADDX.w AND.b AND.l AND.w \
        ANDItoCCR ANDItoSR ASL.b ASL.l ASL.w ASR.b ASR.l ASR.w BCHG BCLR BSET BSR \
        BTST Bcc CHK CLR.b CLR.l CLR.w CMP.b CMP.l CMP.w CMPA.l CMPA.w DBcc DIVS \
        DIVU EOR.b EOR.l EOR.w EORItoCCR EORItoSR EXG EXT.l EXT.w ILLEGAL_LINEA \
        ILLEGAL_LINEF JMP JSR LEA LINK LSL.b LSL.l LSL.w LSR.b LSR.l LSR.w MOVE.b \
        MOVE.l MOVE.q MOVE.w MOVEA.l MOVEA.w MOVEM.l MOVEM.w MOVEP.l MOVEP.w \
        MOVEfromSR MOVEfromUSP MOVEtoCCR MOVEtoSR MOVEtoUSP MULS MULU NBCD NEG.b \
        NEG.l NEG.w NEGX.b NEGX.l NEGX.w NOP NOT.b NOT.l NOT.w OR.b OR.l OR.w \
        ORItoCCR ORItoSR PEA RESET ROL.b ROL.l ROL.w ROR.b ROR.l ROR.w ROXL.b ROXL.l \
        ROXL.w ROXR.b ROXR.l ROXR.w RTE RTR RTS SBCD STOP SUB.b SUB.l SUB.w SUBA.l \
        SUBA.w SUBX.b SUBX.l SUBX.w SWAP Scc TAS TRAP TRAPV TST.b TST.l TST.w UNLINK; do
        printf 'range = 0-131071\nurl = "%s/%s.json.bin"\noutput = "%s/68000/%s"\nnext\n' $tests $t $genesis $t
    done | sed '$d' | curl -fsSL --retry 6 --create-dirs --parallel --parallel-max 16 --fail-early -K -
    from genesis SingleStepTests/m68000 64b253116a3de04aaac4346c43680960dc9b67e5
}

# Game Boy Advance: single-step CPU tests (the first 512 KiB, about 450 tests,
# of each instruction's 22 MiB), jsmolka's tests, FuzzARM, NanoBoyAdvance's
# hardware tests, and the free BIOS they run on.
fetch_gba() {
    gba=test-roms/gba
    steps=https://raw.githubusercontent.com/SingleStepTests/ARM7TDMI/e3097d88d428752736b949d94c094d5da50f0db6/v1
    for f in arm_{b_bl,bx,cdp,data_proc_{immediate,immediate_shift,register_shift},ldm_stm} \
        arm_{ldr_str_{immediate,register}_offset,ldrh_strh,ldrsb_ldrsh,mcr_mrc,mrs,msr_{imm,reg}} \
        arm_{mul_mla,mull_mlal,stc_ldc,swi,swp} \
        thumb_{add_cmp_mov_hi,add_sp_or_pc,add_sub,add_sub_sp,b,bcc,bl_blx_prefix,bl_suffix,bx} \
        thumb_{data_proc,ldm_stm,ldr_pc_rel,ldr_str_{imm,reg}_offset,ldr_str_sp_rel} \
        thumb_{ldrb_strb_imm,ldrh_strh_imm,ldrh_strh_reg,ldrsb_strb_reg,ldrsh_ldrsb_reg}_offset \
        thumb_{lsl_lsr_asr,mov_cmp_add_sub,push_pop,swi,undefined_bcc}; do
        printf 'url = "%s"\noutput = "%s"\n' "$steps/$f.json.bin" "$gba/arm7tdmi/$f.json.bin"
    done | curl -fsSL -r 0-524287 --retry 6 --create-dirs --parallel --parallel-max 8 --fail-early -K -
    jsmolka=https://raw.githubusercontent.com/jsmolka/gba-tests/a7113b67e63f83a9b321696ddd7042ccfad6c881
    fuzz=https://raw.githubusercontent.com/DenSinH/FuzzARM/a675329cd57da48e3e406216ba2d79dd7e09ee20
    nba=https://raw.githubusercontent.com/nba-emu/hw-test/3932a0e54dbb5d94b84798d2d5e462e080b95599
    {
        for f in arm/arm thumb/thumb bios/bios memory/memory nes/nes unsafe/unsafe \
            ppu/{hello,shades,stripes} save/{flash64,flash128,none,sram}; do
            echo "$gba/jsmolka/${f#*/}.gba|$jsmolka/$f.gba"
        done
        for f in ARM_Any THUMB_Any; do
            echo "$gba/fuzzarm/$f.gba|$fuzz/$f.gba"
        done
        for f in archive/irq/cancel-irq-{ie,if,ime} bus/128kb-boundary \
            dma/{burst-into-tears,force-nseq-access,latch,start-delay} haltcnt irq/irq-delay \
            timer/{reload,start-stop} \
            ppu/{bgpd,bgx,dispcnt-latch,sprite-hmosaic,status-irq-dma,vram-mirror}; do
            echo "$gba/hw-test/${f##*/}.gba|$nba/$f/${f##*/}.gba"
        done
    } | get_all
    bios=61158c3ca38e5742425c65ae3d7080c02f59df57
    get $gba/bios/cult-of-gba.bin https://raw.githubusercontent.com/Cult-of-GBA/BIOS/$bios/bios.bin
    from gba Cult-of-GBA/BIOS $bios
    from gba SingleStepTests/ARM7TDMI e3097d88d428752736b949d94c094d5da50f0db6
    from gba jsmolka/gba-tests a7113b67e63f83a9b321696ddd7042ccfad6c881
    from gba DenSinH/FuzzARM a675329cd57da48e3e406216ba2d79dd7e09ee20
    from gba nba-emu/hw-test 3932a0e54dbb5d94b84798d2d5e462e080b95599
}

[ $# -gt 0 ] || set -- gb nes snes ps1 n64 sms genesis gba
for console; do
    case $console in
        gb | nes | snes | ps1 | n64 | sms | genesis | gba) ;;
        *) echo "no test ROMs for $console" >&2; exit 2 ;;
    esac
    rm -rf "test-roms/$console"
    "fetch_$console"
    mkdir -p "$packed/$console"
    archive=$packed/$console/roms-v$version.tar.gz
    tar -c --sort=name --owner=0 --group=0 --numeric-owner --mtime=@0 --mode=u=rwX,go=rX \
        -C test-roms "$console" | gzip -9n > "$archive"
    echo "$console $version $(sha256sum "$archive" | cut -d' ' -f1)"
done
