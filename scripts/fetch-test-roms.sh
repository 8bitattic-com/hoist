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

# Nintendo 64: PeterLemon's tests, which draw a pass or fail per case, each
# with a screenshot of its results. The repository is large, so these come
# a file at a time.
n64=test-roms/n64
rm -rf $n64
lemon=https://raw.githubusercontent.com/PeterLemon/N64/7085543e4a19d8c539fc9e0a4d2869e788b4ed4b
while IFS= read -r f; do
    get "$n64/$f" "$lemon/${f// /%20}"
done <<'LIST'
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
HelloWorld/32BPP/HelloWorldCPU320x240/HelloWorldCPU32BPP320X240.N64
HelloWorld/32BPP/HelloWorldCPU320x240/HelloWorldCPU32BPP320X240.png
Interrupt/VI/InterruptVI.N64
Interrupt/VI/InterruptVI.png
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
echo "Nintendo 64 test ROMs in $n64"
