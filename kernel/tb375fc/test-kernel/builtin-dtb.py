#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2026 buntOS contributors
# SPDX-License-Identifier: GPL-3.0-or-later
# 작업 트리의 setup.c를 고쳐 커널에 넣은 트리를 쓰게 한다(시험용). build.sh prepare가 되돌린다.
#
# LK의 트리를 버리기 전에 LK가 이번 부팅을 왜 시작했는지 읽어 명령줄에 붙인다(2026-12-04).
# /chosen의 atag,boot는 MediaTek 부팅 모드다(0 보통, 8 꺼진 채 충전: 충전기가 꺼진 기기를 켰다).
# initrd 뒤 bootconfig의 androidboot.bootreason은 켠 까닭이다(usb, reboot 들).
# 꺼진 채 충전 부팅에서는 LK가 Wi-Fi·블루투스 펌웨어를 올리지 않으므로 사용자 공간이 데스크톱 대신
# 충전 화면으로 간다(buntos-charging-generator, docs/tb375fc/offmode-charging.md).
import sys
t = sys.argv[1]; dtb = sys.argv[2]
p = t + '/arch/arm64/kernel/setup.c'
s = open(p).read()
inc = '#include <linux/of_fdt.h>\n'
old1 = '''static void __init setup_machine_fdt(phys_addr_t dt_phys)
{
	int size = 0;
	void *dt_virt = fixmap_remap_fdt(dt_phys, &size, PAGE_KERNEL);
	const char *name;

	if (dt_virt)
		memblock_reserve(dt_phys, size);

'''
new1 = '''extern const char __tb375fc_dtb[];

/*
 * The bootloader says why it started in its own tree: atag,boot in /chosen holds the
 * MediaTek boot mode (0 normal, 8 power-off charging: a charger powered the tablet on)
 * and the bootconfig after its initrd holds androidboot.bootreason. The built-in tree
 * drops both, so hand them to user space as buntos.lk_bootmode= and buntos.lk_bootreason=.
 * In power-off charging LK does not load the Wi-Fi and Bluetooth firmware.
 */
static u32 tb375fc_lk_bootmode = U32_MAX;
static char tb375fc_lk_bootreason[24];

static u64 __init tb375fc_lk_cells(const fdt32_t *p, int len)
{
	if (len == 8)
		return ((u64)fdt32_to_cpu(p[0]) << 32) | fdt32_to_cpu(p[1]);
	return len == 4 ? fdt32_to_cpu(p[0]) : 0;
}

static void __init tb375fc_lk_bootreason_from(const char *s, const char *e)
{
	const char *k = strnstr(s, "androidboot.bootreason", e - s);
	size_t i = 0;

	if (!k)
		return;
	k += strlen("androidboot.bootreason");
	while (k < e && (*k == ' ' || *k == '=' || *k == '"'))
		k++;
	while (k < e && i < sizeof(tb375fc_lk_bootreason) - 1 &&
	       (isalnum(*k) || *k == '_' || *k == '-' || *k == ','))
		tb375fc_lk_bootreason[i++] = *k++;
	tb375fc_lk_bootreason[i] = '\\0';
}

static void __init tb375fc_lk_boot_info(phys_addr_t lk)
{
	u64 start = 0, end = 0, n;
	int size = 0, off, len;
	const fdt32_t *p;
	void *fdt;
	u8 *t;

	if (!lk || !IS_ALIGNED(lk, 8))
		return;
	fdt = fixmap_remap_fdt(lk, &size, PAGE_KERNEL);
	if (!fdt)
		return;
	off = fdt_path_offset(fdt, "/chosen");
	if (off < 0)
		return;
	p = fdt_getprop(fdt, off, "atag,boot", &len);
	if (p && len >= 12)
		tb375fc_lk_bootmode = get_unaligned_le32((const u8 *)p + 8);
	p = fdt_getprop(fdt, off, "linux,initrd-start", &len);
	if (p)
		start = tb375fc_lk_cells(p, len);
	p = fdt_getprop(fdt, off, "linux,initrd-end", &len);
	if (p)
		end = tb375fc_lk_cells(p, len);
	if (!start || end <= start)
		return;
	n = min_t(u64, end - start, SZ_64K);
	t = early_memremap(end - n, n);
	if (!t)
		return;
	if (n > 20 && !memcmp(t + n - 12, "#BOOTCONFIG\\n", 12)) {
		u32 bsize = get_unaligned_le32(t + n - 20);

		if (bsize <= n - 20)
			tb375fc_lk_bootreason_from((const char *)t + n - 20 - bsize,
						   (const char *)t + n - 20);
	}
	early_memunmap(t, n);
}

static void __init tb375fc_lk_cmdline(void)
{
	char arg[64];

	if (tb375fc_lk_bootmode == U32_MAX)
		return;
	snprintf(arg, sizeof(arg), " buntos.lk_bootmode=%u", tb375fc_lk_bootmode);
	strlcat(boot_command_line, arg, COMMAND_LINE_SIZE);
	if (!tb375fc_lk_bootreason[0])
		return;
	snprintf(arg, sizeof(arg), " buntos.lk_bootreason=%s", tb375fc_lk_bootreason);
	strlcat(boot_command_line, arg, COMMAND_LINE_SIZE);
}

static void __init setup_machine_fdt(phys_addr_t dt_phys)
{
	int size = 0;
	void *dt_virt = (void *)__tb375fc_dtb;
	const char *name;

	/* Read why the bootloader started before its tree is dropped */
	tb375fc_lk_boot_info(dt_phys);

	/* Test kernel: ignore the bootloader's tree and use the built-in one */
	dt_phys = __pa_symbol(__tb375fc_dtb);

'''
old2 = '''	/* Early fixups are done, map the FDT as read-only now */
	fixmap_remap_fdt(dt_phys, &size, PAGE_KERNEL_RO);

'''
new2 = '''	/* The built-in bootargs are in boot_command_line now */
	tb375fc_lk_cmdline();

'''
assert s.count(old1) == 1 and s.count(old2) == 1 and s.count(inc) == 1
s = s.replace(inc, inc + '#include <linux/ctype.h>\n#include <linux/io.h>\n#include <linux/libfdt.h>\n#include <linux/unaligned.h>\n')
s = s.replace(old1, new1).replace(old2, new2)
open(p, 'w').write(s)
# REUSE-IgnoreStart
open(t + '/arch/arm64/kernel/tb375fc-dtb.S', 'w').write(f'''/* SPDX-License-Identifier: GPL-2.0 */
	.section .rodata, "a"
	.balign 8
	.globl __tb375fc_dtb
__tb375fc_dtb:
	.incbin "{dtb}"
''')
# REUSE-IgnoreEnd
m = t + '/arch/arm64/kernel/Makefile'
ms = open(m).read()
if 'tb375fc-dtb.o' not in ms:
    ms += '\nobj-y += tb375fc-dtb.o\n'
    open(m, 'w').write(ms)
print('적용')
