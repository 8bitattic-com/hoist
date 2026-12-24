// @ts-check
import { defineConfig } from 'astro/config';
import starlight from '@astrojs/starlight';
import { satteri } from '@astrojs/markdown-satteri';
import { satteriRelativeMarkdownLinks } from '@system76/satteri-relative-markdown-links';

// Published to GitHub Pages, under the repository's name.
const site = 'https://8bitattic-com.github.io';
const base = '/hoist';

export default defineConfig({
	site,
	base,
	markdown: {
		// Pages link to each other by file path (`./building.md`), which also
		// works on GitHub; this turns those into site URLs under `base`.
		processor: satteri({
			mdastPlugins: [
				satteriRelativeMarkdownLinks({
					base,
					trailingSlash: 'always',
					// Starlight serves the docs collection from the site root.
					collections: { docs: { base: false } },
				}),
			],
		}),
	},
	integrations: [
		starlight({
			title: 'hoist',
			description: 'A Rust ROM recompiler for the browser.',
			customCss: ['./src/styles/custom.css'],
			head: [
				{ tag: 'meta', attrs: { property: 'og:image', content: `${site}${base}/hoist-og.jpg` } },
			],
			sidebar: [
				{ label: 'Overview', slug: 'index' },
				{
					label: 'Compatibility',
					items: [
						{ label: 'Overview', slug: 'compatibility' },
						{
							label: 'Consoles',
							items: [
								'compatibility/game-boy-color',
								'compatibility/nes',
								'compatibility/super-nes',
								'compatibility/playstation',
								'compatibility/nintendo-64',
								'compatibility/master-system',
								'compatibility/mega-drive',
								'compatibility/game-boy-advance',
							],
						},
						{ label: 'Games', items: [{ autogenerate: { directory: 'compatibility/games' } }] },
					],
				},
				{ label: 'Guides', items: [{ autogenerate: { directory: 'guides' } }] },
				{ label: 'Internals', items: [{ autogenerate: { directory: 'internals' } }] },
				{ label: 'Reference', items: [{ autogenerate: { directory: 'reference' } }] },
			],
		}),
	],
});
