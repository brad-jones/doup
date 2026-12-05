# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [v0.2.0](https://github.com/brad-jones/doup/compare/v0.1.7...76c487a7aeccb4f5f463372c5cb67bfc0377c261) (2026-12-05)

### Added

* added the proxy ([76c487a](https://github.com/brad-jones/doup/commit/76c487a7aeccb4f5f463372c5cb67bfc0377c261))
* added a github action ([d79e48d](https://github.com/brad-jones/doup/commit/d79e48d80a8410e585a0af1b7c75ef1ac00e276d))

### Fixed

* allow repo config to be overridden in local mode ([80ac581](https://github.com/brad-jones/doup/commit/80ac5810717f5effa8a18ffbc938dc9efeb6ede8))
* **ssh:** just quieten the clippy warning on windows ([ac9f923](https://github.com/brad-jones/doup/commit/ac9f923b1836ee8ce78852eec1b133674dfae910))

### Changed

* add new mbx instructions ([f3227f5](https://github.com/brad-jones/doup/commit/f3227f5ec8bb17c62a7196b7a01ba782d63b549a))
* make less logging noise ([77568d2](https://github.com/brad-jones/doup/commit/77568d21e1245d69430df8aa40584abcbd245b4f))
* **wip:** send host-api.run container logs to tracing ([1dbb4aa](https://github.com/brad-jones/doup/commit/1dbb4aa8d7b569bd108fd2fe5d5b2d435595083a))
* ignore gha action dist file ([5f0205d](https://github.com/brad-jones/doup/commit/5f0205d7a0966cc7582475ef2eae15ce5f1776a6))
* tweak mbx cache settings ([8769b65](https://github.com/brad-jones/doup/commit/8769b65b111bb294d6ec07cee666038db09083a5))
* run mbx dr ([160ee50](https://github.com/brad-jones/doup/commit/160ee50774f09a1a60e388925c7ec2589062f120))
* keep mbx caches separate from one another ([30e1e59](https://github.com/brad-jones/doup/commit/30e1e5960928ed9dea5b10ff7a919b9b52023b7e))
* test out the warm cache build time again ([99de622](https://github.com/brad-jones/doup/commit/99de622be7cff7e5a1f8bfaf5a4609388403ebe3))
* add mbx gc ([9d06e0e](https://github.com/brad-jones/doup/commit/9d06e0e8d8bc95f1a18c65239097ac61786414ec))
* fully adopt mbx and drop sscache ([bcd85e3](https://github.com/brad-jones/doup/commit/bcd85e37730d0badfa96259e1611a3a494fb22cb))
* test out warm cache ([a447ce7](https://github.com/brad-jones/doup/commit/a447ce782c2031bebf6bd027bb9bc0aa7bb21ac0))
* make sure we are actually using mbx ([17817ca](https://github.com/brad-jones/doup/commit/17817ca7c37d27f87935d0e8eb4708acc68944a8))
* change the way we export MBX_CACHE_DIR ([43deb49](https://github.com/brad-jones/doup/commit/43deb491b1f0d1034fbd209bebeeb9b8e52c2379))
* just do the caching ourselves ([269fd29](https://github.com/brad-jones/doup/commit/269fd29cfa457265614d1e260645dc34c7c63f4e))
* use cache-key instead ([2d57891](https://github.com/brad-jones/doup/commit/2d5789119bd9e44c5f2b727d5294a982bc45770c))
* cache per target to stop gnu and musl fighting ([f613910](https://github.com/brad-jones/doup/commit/f613910578208776ebdd3cd3c763f4e0777ae473))
* now lets see how mbx works across the other platforms ([52e92e3](https://github.com/brad-jones/doup/commit/52e92e38fea16f4126f0a13ad59c7a7b4b4ae414))
* **wip:** test mbx cache ([3676761](https://github.com/brad-jones/doup/commit/36767617cec08d83ef58a9da8042b3c12be29309))
* set save-on-workflow-dispatch to true ([ac5ab6c](https://github.com/brad-jones/doup/commit/ac5ab6c9b4a5aea72703563a37e28b6cc1cddad7))
* lets play with mbx ([46b2cf5](https://github.com/brad-jones/doup/commit/46b2cf55b4b7625d7c384285404c38b0f727fa5b))
* fix zigbuild sscache ([8469456](https://github.com/brad-jones/doup/commit/846945690c4f30163fc916b3af92e507ddc2d5a9))
* zigbuild matrix ([edb2484](https://github.com/brad-jones/doup/commit/edb2484eff6dc8dcc8f16ad947e96f0b4d07c883))
* fix zig build ([812abde](https://github.com/brad-jones/doup/commit/812abde6e624f6ee7950816d69170c5eb8bd4d02))
* make zigbuild use sscache ([523e208](https://github.com/brad-jones/doup/commit/523e208cd20b5803f6132c0f8bc29e3795b05340))
* testing out cross compilation with zigbuild ([8a25fb6](https://github.com/brad-jones/doup/commit/8a25fb6cc3a765e7bab8b7b4a3ff3fc3838af682))
* disable sccache on windows ([6f71f69](https://github.com/brad-jones/doup/commit/6f71f69a0c48204337372600ddd79d69db936bb3))
* enable windows build ([17fad54](https://github.com/brad-jones/doup/commit/17fad54f838907f0acef48fa2dc72027015d6c4e))
* make our update workflow download the latest version of doup ([9a0852f](https://github.com/brad-jones/doup/commit/9a0852f692a0149f2e34466366c7b4656617cc9c))
* remove old benchmark workflow ([7a291a6](https://github.com/brad-jones/doup/commit/7a291a62965d5ec3eb1f8321cc25f7a4908466fc))

### [v0.1.7](https://github.com/brad-jones/doup/compare/v0.1.6...v0.1.7) (2026-12-02)

#### Changed

* small fix for changelog generation ([a3ffc42](https://github.com/brad-jones/doup/commit/a3ffc4276f84a958f3386e6171258a330f0b607b))
* change the name from release-pr to release-prepare to match the naming of the scripts ([cdea0bd](https://github.com/brad-jones/doup/commit/cdea0bd62d8ed162a6f7cc8c6ed9a2ce37d7c120))
* more tweaks to the artifact table ([e7e2c84](https://github.com/brad-jones/doup/commit/e7e2c84a1cf3fa0f1b67e3af2e27caa8de658a13))
* remove file column ([039e191](https://github.com/brad-jones/doup/commit/039e1919630a8919659c88aea9dc477a9dd75c30))
* **apm:** update instructions around writing crust scripts ([a77f257](https://github.com/brad-jones/doup/commit/a77f257454635a0fcb565f21a2479f92e0b825ca))
* show a nice little artifacts table ([b667180](https://github.com/brad-jones/doup/commit/b667180e9e3c8323942a394c7170d22eb8e0cdda))

### [v0.1.6](https://github.com/brad-jones/doup/compare/v0.1.5...v0.1.6) (2026-12-02)

#### Changed

* build aarch64-apple-darwin ([ec972a7](https://github.com/brad-jones/doup/commit/ec972a7322c0db252e5e20d4f770a4016c88e401))
* setup pr based releases ([ea86024](https://github.com/brad-jones/doup/commit/ea8602424ce863aa067cb85e9208c99d93a7ef04))

### [v0.1.5](https://github.com/brad-jones/doup/compare/v0.1.4...v0.1.5) (2026-12-02)

#### Fixed

* minor tweaks to release logging ([1be2b47](https://github.com/brad-jones/doup/commit/1be2b47ab52f3728da67988394c60f607387c688))

### [v0.1.4](https://github.com/brad-jones/doup/compare/v0.1.3...v0.1.4) (2026-12-02)

#### Fixed

* ignore the release commit from changelogs ([6eae91c](https://github.com/brad-jones/doup/commit/6eae91cc63f57336ffe9f40bdd3b11f7c5156030))

### [v0.1.3](https://github.com/brad-jones/doup/compare/v0.1.2...v0.1.3) (2026-12-02)

#### Fixed

* **release:** i think if the commit matches the tag then it will be ignored in the changelog by default, which is what we are after. ([ca45791](https://github.com/brad-jones/doup/commit/ca457917cb78d0d69879fc40f3b03402fabeebe6))

#### Changed

* **release:** v0.1.3 ([3152eb6](https://github.com/brad-jones/doup/commit/3152eb6810ce26fa99cdbb5069100cdbaf601c80))
* fix task file typo ([c7e9273](https://github.com/brad-jones/doup/commit/c7e9273b1347405f66928a38e0d7d1224dc6e899))
* bump apm lock file ([590e017](https://github.com/brad-jones/doup/commit/590e01781851b22d5fda16cd2bb1c0c9c90342ac))

### [v0.1.2](https://github.com/brad-jones/doup/compare/v0.1.1...v0.1.2) (2026-12-01)

#### Fixed

* what happens if we generate the gh notes before the claude release commit ([8d818cf](https://github.com/brad-jones/doup/commit/8d818cff02ac4c84cec299137399f35353ffcc6c))

#### Changed

* **release:** 0.1.2 ([7f3e60f](https://github.com/brad-jones/doup/commit/7f3e60fbde47caecf1dd6e9c242d75cf2e44e825))

### [v0.1.1](https://github.com/brad-jones/doup/compare/v0.1.0...v0.1.1) (2026-12-01)

#### Fixed

* really just want see what happens on the next release ([1f34940](https://github.com/brad-jones/doup/commit/1f349406a05d1ee4741b24bde0f781bfa264fcd9))

#### Changed

* **release:** 0.1.1 ([ba0819b](https://github.com/brad-jones/doup/commit/ba0819b120b6501400d5da1ef9677785352d5b4c))

## v0.1.0 (2026-12-01)

### Added

* initial release ([cdad042](https://github.com/brad-jones/doup/commit/cdad04273ee429887a1eee056249d27253dfdd98))
* **cli:** clone repos to temp dirs on update with configurable git backend ([8fb036e](https://github.com/brad-jones/doup/commit/8fb036e61c0dc459b89363a0fdbcc1fdbf4b935a))

### Fixed

* **cli:** allow top-level env keys containing underscores ([9632bd7](https://github.com/brad-jones/doup/commit/9632bd75055ebff9e290f4c7f80546cf57e24d62))
* **git:** hand the Windows ssh agent pipe to ssh via a config file ([37b16f9](https://github.com/brad-jones/doup/commit/37b16f986d66518a0ae0b8dd7e9da9e84f67c035))

### Changed

* **release:** 0.1.0 ([94d9772](https://github.com/brad-jones/doup/commit/94d97729ad8634492dfb864a334dfa5f535dbb29))
* need to prefix the gh release cmd too ([890f5a8](https://github.com/brad-jones/doup/commit/890f5a82b686ef59393842251de229a6e01fc1c8))
* I think convco expects the tag to be prefixed with a v ([41cc376](https://github.com/brad-jones/doup/commit/41cc376dc23b2586600b63742bfe4f85c900ad68))
* last few tweaks, hopefully this one might launch ([850aa4c](https://github.com/brad-jones/doup/commit/850aa4cbaed20508dda49c81523a0a7ea9c5f05c))
* refactored a bunch of things ([6f69aa2](https://github.com/brad-jones/doup/commit/6f69aa2e9acc31793ab8174227063f1883c7750b))
* **debug:** our paths are not correct it seems ([e56135b](https://github.com/brad-jones/doup/commit/e56135b5c084bf6c3515248fa2b3ca4f4c8160aa))
* **versioning:** output versions ([98c7261](https://github.com/brad-jones/doup/commit/98c726188d3c76fc83f9a4050aa813eb1c7d0e77))
* **debug:** lets see if this works ([07472c6](https://github.com/brad-jones/doup/commit/07472c685b7d43175ce59750a04bf79902620bb2))
* **debug:** the token is not being passed into wkg:publish for some reason ([db6a9a7](https://github.com/brad-jones/doup/commit/db6a9a70b34417db386b132d1e40364ef69f93c1))
* **versioning:** move target env var to whole job because we are now running rustup earlier ([8144815](https://github.com/brad-jones/doup/commit/814481568cf8d13695ff2bdfe5d24440eeaa97a0))
* **versioning:** still needs to be after sscache is setup ([e4bd8bf](https://github.com/brad-jones/doup/commit/e4bd8bf21c67cf7fec524d74a25f7b7156682df3))
* **versioning:** we still need the rust toolchain because we call cargo at the end of the bump-version.ts script ([28c6c8b](https://github.com/brad-jones/doup/commit/28c6c8bc0ecb2422cbf7503f02508cfc0adbb20d))
* fix up these typescript file now that we added typescript formatting to dprint ([b66ac6a](https://github.com/brad-jones/doup/commit/b66ac6a27f2481e54a889ad7a5b34dda0dc0f045))
* **versioning:** we now have a nice script to the version bump ([f223eb6](https://github.com/brad-jones/doup/commit/f223eb62274c088c0f8553327ac97806f15cd0c5))
* put the version bumping after the sscache setup ([36d4719](https://github.com/brad-jones/doup/commit/36d471999ab6e8e3499902dc99d5691b218d7c9d))
* reset all version numbers back to our starting point ([d372e5a](https://github.com/brad-jones/doup/commit/d372e5a0bdc0f6322d69072984f51fa8c41cf9f4))
* **wip:** put built artifacts into their own folder ([6ed2606](https://github.com/brad-jones/doup/commit/6ed2606e282df4ec0dd634ae57fe7824d8f2d9b2))
* **wip:** working on the pipeline now ([b0c8749](https://github.com/brad-jones/doup/commit/b0c8749c042ef4582eb59f14eebd70df56071627))
* **wip:** bump doup lock ([e8e3ae3](https://github.com/brad-jones/doup/commit/e8e3ae3f41f91bbf3788f5b5ba5187c27a8f5e6c))
* **wip:** added the doup pr fingerprint to force pr updates when doup it's self changes ([db630ba](https://github.com/brad-jones/doup/commit/db630ba50c16eca00b97cad6f84d1d943cf5b740))
* **wip:** bump doup lock file ([62161f7](https://github.com/brad-jones/doup/commit/62161f7d7bc11529aa2239168613c8a62f6a35ec))
* **wip:** additional branch safety ([912406a](https://github.com/brad-jones/doup/commit/912406a951c9fdc4a319e1b172173efa9a25055c))
* **wip:** further perf improvements, we now get branch info from the github api ([141abaa](https://github.com/brad-jones/doup/commit/141abaada4ed78a98468758a8b557053874eeeff))
* **wip:** perf and logging improvements ([e9769b3](https://github.com/brad-jones/doup/commit/e9769b3740a3719dc569c13ec9670591cafd73f8))
* **wip:** dry up the config layer a bit ([257339f](https://github.com/brad-jones/doup/commit/257339f704620f04bf35a0c9d88691a0d96dbc22))
* **wip:** fix update workflow env var ([f5ae34f](https://github.com/brad-jones/doup/commit/f5ae34f1807d640986e11594efa5781032d8b3fe))
* **wip:** fix up the branch names for official doup plugins ([2eece60](https://github.com/brad-jones/doup/commit/2eece6048ffe5e2d43310cc309600dfd6d8323e5))
* **wip:** minor vscode rust settings changes ([b049568](https://github.com/brad-jones/doup/commit/b0495688ed2b1638f0401efa6aeddd0e4be80d78))
* **wip:** added local mode ([a156dcb](https://github.com/brad-jones/doup/commit/a156dcba2665c068ade4a732936e7235e01707bb))
* **wip:** no longer need to build the plugins they will get downloaded in theory ([4ab4b34](https://github.com/brad-jones/doup/commit/4ab4b3438441d5471004c490b6e35a74cf2dd8e9))
* **wip:** made wkg packages installable ([60fb94d](https://github.com/brad-jones/doup/commit/60fb94d2c3c83e195e3021a009d78c48be3eb348))
* **wip:** published the plugins ([d5269ad](https://github.com/brad-jones/doup/commit/d5269ad54e375680a5b5b6a1371bf44d228aaf67))
* **wip:** published the wit contract ([2ce093d](https://github.com/brad-jones/doup/commit/2ce093dc15a4c3409629f50a68919cbf6256ce54))
* **wip:** refactored the session pool ([5cf8c4b](https://github.com/brad-jones/doup/commit/5cf8c4b42ba985f9e6e3376301a28e84a5cf6780))
* **wip:** refactored main logic into doup-core ([1f8d2d9](https://github.com/brad-jones/doup/commit/1f8d2d9c1e7a6d981fff5c6f46b1e6107e1cc3f1))
* **wip:** add cargo doc to linting checks ([c3e9087](https://github.com/brad-jones/doup/commit/c3e9087d31225167549ecc016d5620505a388633))
* **wip:** plugins now use strongly typed thiserror instead of anyhow ([5a29028](https://github.com/brad-jones/doup/commit/5a2902880d84ac4e824b5e6957ca30aa8b5c5488))
* **wip:** made doup-config read env vars more like dotnet ([015d622](https://github.com/brad-jones/doup/commit/015d622126b0da28d994efe20de2daf57ecaf474))
* **wip:** improve doup-config test coverage ([565c856](https://github.com/brad-jones/doup/commit/565c85652223771a2a827712a79b85466e27826d))
* **wip:** doup-config readme and other improvements ([19d8146](https://github.com/brad-jones/doup/commit/19d814637e8dc273fc730c700bb41d6b70b92224))
* **wip:** remove anyhow from doup-config ([23bc74d](https://github.com/brad-jones/doup/commit/23bc74d424d5eb7e46a11ddeb186f04fee2455da))
* **wip:** minor comment changes ([f7027d0](https://github.com/brad-jones/doup/commit/f7027d04507d1e6e2fa0e7d9944f8b9d0a87ccae))
* **wip:** add delete branch support ([4059bec](https://github.com/brad-jones/doup/commit/4059becd138374ac6b4e7b16a1d07b041b0fae83))
* **wip:** added close pr support ([81de3a8](https://github.com/brad-jones/doup/commit/81de3a8dbaa326dd6500326dc100d98405d4d3f0))
* **wip:** disable some runners to save time and money while we are in this heavy dev phase ([9ff1a18](https://github.com/brad-jones/doup/commit/9ff1a18a916d0099b634697eb4069b6b1e209c7d))
* **wip:** use my existing renovate bot identity to run doup for now ([4df5aa1](https://github.com/brad-jones/doup/commit/4df5aa185e43e4cc40f1776ec1da7cf249506c87))
* **wip:** fix cog check ([f5baa11](https://github.com/brad-jones/doup/commit/f5baa112f2d2065b3dc7a08390a3e2673fecfb76))
* **wip:** reconciliation changes ([7a200b0](https://github.com/brad-jones/doup/commit/7a200b0cd94268d5269c9a4ac97b4d31263d63e8))
* **wip:** pass token into platform plugin in ci ([2f51e37](https://github.com/brad-jones/doup/commit/2f51e377c35a74799c23c2f4b24810ba96f01d0a))
* **wip:** added create and update pull requests ([a492af3](https://github.com/brad-jones/doup/commit/a492af3bba4124146fc00597b6c6b5d2ac7e14f2))
* **wip:** cargo caching ([22ff118](https://github.com/brad-jones/doup/commit/22ff118ee439754e668d75316f473f983f756053))
* **wip:** tweaks to session policy ([dd23ba8](https://github.com/brad-jones/doup/commit/dd23ba8ff4a238db57c272689213228fc021e84e))
* **wip:** swapped out custom cargo resolver for a docker based solution instead ([881375e](https://github.com/brad-jones/doup/commit/881375e97d72a22572f5b465ad4827dc7fb11e8d))
* **wip:** a more robust cargo resolver ([04f4db5](https://github.com/brad-jones/doup/commit/04f4db5fa155fcdcfe0b8aba3a1453936702fa9a))
* **wip:** added apply-updates ([6de718e](https://github.com/brad-jones/doup/commit/6de718ed42774162777a33df280d4ec714f196b5))
* **wip:** git worktrees ([5b73b7c](https://github.com/brad-jones/doup/commit/5b73b7ccd543eaad21f7143ba31d78cf8b9c2a97))
* **wip:** implemented list_open_prs and list_closed_prs ([e30ab55](https://github.com/brad-jones/doup/commit/e30ab5568b802a8887a1738715a16663d95b26da))
* **wip:** added list_open_prs and list_closed_prs to platform ([d468ad4](https://github.com/brad-jones/doup/commit/d468ad405ca0db0afd5995a31c2a890a2390916e))
* **wip:** list branches ([f6ab3c2](https://github.com/brad-jones/doup/commit/f6ab3c2a1abfb5497677ffea80056fe0baf29320))
* **wip:** added current-version to dependency ([04db2ea](https://github.com/brad-jones/doup/commit/04db2ea917ccb4f04533784f527a25f716ab5a8e))
* **wip:** added some todo notes ([36f6756](https://github.com/brad-jones/doup/commit/36f67560373169984b61e6f56492ce523404f185))
* **wip:** remove all these docs, they are kinda out of date and poisoning LLMs ([b35a3d4](https://github.com/brad-jones/doup/commit/b35a3d4291f66cb9a68657e2cb1626d2efbea340))
* **wip:** print to stderr so it is unbuffered ([2a5784f](https://github.com/brad-jones/doup/commit/2a5784f92f3eab0cf6fcc63ae0988d1ecc7cf4b8))
* **wip:** inject github token into cargo plugin ([40b68d0](https://github.com/brad-jones/doup/commit/40b68d088448d7a606c8202ba60a309439d22790))
* **wip:** fix clippy warnings ([17c9a03](https://github.com/brad-jones/doup/commit/17c9a038a721a6a206786167ae33eab0a66118f0))
* **wip:** fetch_release_notes ([097c839](https://github.com/brad-jones/doup/commit/097c8394f8ae8d34a87251a73a3b53753805fdf2))
* **wip:** make clippy run in vscode ([7cd76a2](https://github.com/brad-jones/doup/commit/7cd76a25f90ae6813d11abf75408c57ed75957e6))
* **wip:** fix clippy warnings ([fc532b9](https://github.com/brad-jones/doup/commit/fc532b9bec19a0fa563897e02d110c2bf6353ca9))
* **wip:** reformat some docs ([9931c61](https://github.com/brad-jones/doup/commit/9931c6135c82ac79e4db908db53743b039c6dfdb))
* **wip:** refactored the cargo http call ([d4c4ac1](https://github.com/brad-jones/doup/commit/d4c4ac1da1e598fb90e602fcd1a7c8b608170f4d))
* **wip:** just some refactoring of the host crate ([b26d0e1](https://github.com/brad-jones/doup/commit/b26d0e1d493d13634efa6d824539f3485362a71c))
* **wip:** wasi p3 async ([d7f2b31](https://github.com/brad-jones/doup/commit/d7f2b319710ab89bbabb6afab16ea68228b46303))
* **wip:** removed the need for the workspace dir on lookup_versions ([27b14ae](https://github.com/brad-jones/doup/commit/27b14aed03036ab8331ec19a64db9830035fb156))
* **wip:** small tweaks to wasi http code ([12781c6](https://github.com/brad-jones/doup/commit/12781c658b16c772395b66f6de1e5f03745d1c04))
* **wip:** added wasi http ([66dd033](https://github.com/brad-jones/doup/commit/66dd033230e7ecf6b01682a82758d81cca954d80))
* **wip:** added cargo plugin ([29552a0](https://github.com/brad-jones/doup/commit/29552a0503acd4e9ebcdf20dd83af62a5d4684e9))
* **wip:** re-enable linting here ([6a92ce4](https://github.com/brad-jones/doup/commit/6a92ce4d3ec48aa9835313e192919ea1f0f136ea))
* **wip:** fix some clippy warnings ([95d0bce](https://github.com/brad-jones/doup/commit/95d0bce697988155e744d0eb628cef27b4eb255b))
* **wip:** ok back on track, lets get this done yeah ([2b0a7c7](https://github.com/brad-jones/doup/commit/2b0a7c760b53f8710dbbd45ffc97a90b724c5feb))
* **wip:** out attempt at a plugin host using generics ([853904e](https://github.com/brad-jones/doup/commit/853904ea338670adc94ff65973fc12815abb062a))
* **wip:** mvp plugin host ([a8f76ca](https://github.com/brad-jones/doup/commit/a8f76ca7b80181b0f2b2765083b4eb86e9f6f73f))
* **wip:** gstring update ([c6c4361](https://github.com/brad-jones/doup/commit/c6c4361bf6e557d444f1687e9581f16f344a4a65))
* **wip:** added some images ([29b3395](https://github.com/brad-jones/doup/commit/29b33956a9c26456fe197f8a85d8887244c4bd66))
* **wip:** added parking lot ([65bb3cf](https://github.com/brad-jones/doup/commit/65bb3cfdd701d4a0240bdf0ff0bf6877d1476b0d))
* **wip:** got a new class macro now ([841ef64](https://github.com/brad-jones/doup/commit/841ef646c751e8169fc3bc2080031afac8473644))
* **wip:** deleted the class stuff, I knew it was a bad idea when I started. Super amazing at how powerful the rust macro system is. ([66b8641](https://github.com/brad-jones/doup/commit/66b8641c07372b4b175ab97b4a1a55a695aaae4b))
* **wip:** late static binding, lol this is getting crazy ([63cbd3b](https://github.com/brad-jones/doup/commit/63cbd3b90031e1e1cb31f176865f292cc27384ac))
* **wip:** added class_interface ([53fa2dd](https://github.com/brad-jones/doup/commit/53fa2ddd702387aa013a6383546937734634de28))
* **wip:** prefixed stuff with g ([3ad4303](https://github.com/brad-jones/doup/commit/3ad430384dcc335c4da472f7107338b3d74424d8))
* **wip:** default constructors ([398222e](https://github.com/brad-jones/doup/commit/398222ec0cc0426dcd06596669047ccd99494a87))
* **wip:** implements and abstract ([6580023](https://github.com/brad-jones/doup/commit/65800236094899a91a46b728ae8e50b3128b4e05))
* **wip:** make tests pass ([0850db0](https://github.com/brad-jones/doup/commit/0850db0880657411ec83865d3590dc3a883885a0))
* **wip:** fixes for doc comments ([38302ea](https://github.com/brad-jones/doup/commit/38302ea46be681e2507cf6a600e4a6753caad9b3))
* **wip:** extra doc comment ([0095cb0](https://github.com/brad-jones/doup/commit/0095cb07546a9d4f833cb9808eda9e5aded95b16))
* **wip:** moved miri:run ([2dc29c3](https://github.com/brad-jones/doup/commit/2dc29c3c114ec332f8d62ec0334912e8b4bef6f8))
* **wip:** new class system ([f4a4f5e](https://github.com/brad-jones/doup/commit/f4a4f5ecea64de7d41b6ef40d21368486e96cd60))
* **wip:** added some charts to our benchmarks ([79bde36](https://github.com/brad-jones/doup/commit/79bde368ae806d6244519f5d1d37283ad07f1a26))
* **wip:** fixed up the main design UB and re-built a new poc ([dbe3326](https://github.com/brad-jones/doup/commit/dbe33262a44f79e84e5a66c118f0933707ff013c))
* **wip:** added async support to inheritance design ([a1afb54](https://github.com/brad-jones/doup/commit/a1afb54f32c342f0fb1644cd25e424c972d52f80))
* **wip:** added a third inheritance design ([3f537e8](https://github.com/brad-jones/doup/commit/3f537e8b9a6a96011bef9ce1d9d7c9b1cb203710))
* **wip:** tested the unsafe design with miri, seemed to pass ([ca04f04](https://github.com/brad-jones/doup/commit/ca04f04bc07651007f4b64597dfe31915c0b2654))
* **wip:** benchmarked the inheritance designs ([9f87177](https://github.com/brad-jones/doup/commit/9f87177f9a4f086f27e6f086073948671fe3b303))
* **wip:** added some research docs on a better inheritance model ([8828c8a](https://github.com/brad-jones/doup/commit/8828c8abf0f2a968477575e3e269aadd8b1e6f1d))
* **wip:** added inheritance of sorts ([0652e5e](https://github.com/brad-jones/doup/commit/0652e5e0a72440d90bf6b372e8dbeb355f9c82ef))
* **wip:** added generics support ([4a661bc](https://github.com/brad-jones/doup/commit/4a661bc52a8edbed19282af52e12de4c50e3f4d3))
* **wip:** added class_prop macro ([2078cc5](https://github.com/brad-jones/doup/commit/2078cc52454ac9cbd113907b288363964f856a08))
* **wip:** added galvanize-rs, oh my what have I done ([c22d6d2](https://github.com/brad-jones/doup/commit/c22d6d2f39bbfb37cb63b8880d347e50cf53a2fa))
* **wip:** broke some things, trying different things, not sure if I will keep or revert yet but want to save progress all the same ([e068c38](https://github.com/brad-jones/doup/commit/e068c3836af8c17acef304f247ab155ca49715e6))
* **wip:** bump apm lockfile ([85ae2b8](https://github.com/brad-jones/doup/commit/85ae2b8c6cc30813c6568e24ad82176d1fe8955c))
* **wip:** fmt change ([867e96b](https://github.com/brad-jones/doup/commit/867e96b9d4c382fe88cabaebf93bf1f1bc7bf2f1))
* **wip:** bit of a refactor, we now have a third plugin wrapper ([40e9231](https://github.com/brad-jones/doup/commit/40e923134674df5cd481a1f5138b992c2acb130d))
* **wip:** wired up plugin config ([21ea3a6](https://github.com/brad-jones/doup/commit/21ea3a615fa0336ad48e79ac91238c3199c62e76))
* **wip:** we now have a plugin runtime instead of a simple loader ([8238c60](https://github.com/brad-jones/doup/commit/8238c60518f501541aa652943c04fe627fd783a7))
* **wip:** just moved some stuff around, no real changes ([32e0577](https://github.com/brad-jones/doup/commit/32e0577ab8028bb780a2d068eb8d5e4ca8b469d1))
* **wip:** plugins are loading locally, lets see if the pipeline is good ([7530900](https://github.com/brad-jones/doup/commit/75309005709b09927a3737728b22c3e29667f9e1))
* **wip:** build some plugins ([0f4c97d](https://github.com/brad-jones/doup/commit/0f4c97db515986740d6fe4a4feb6c6fc440de230))
* **wip:** cool it works but I don't think we would typically do this ([39f533a](https://github.com/brad-jones/doup/commit/39f533a89198e465917d029cdf2fa1394107ead4))
* **wip:** duh it's meant to be use ([8e35632](https://github.com/brad-jones/doup/commit/8e356322d9029b3b51846e9098c0d5fa14bf14ae))
* **wip:** add plugin to env var name ([1ce373d](https://github.com/brad-jones/doup/commit/1ce373d089c5ff04a7a697e0b4c61283113969e5))
* **wip:** change env var prefixes ([d007d43](https://github.com/brad-jones/doup/commit/d007d43d0d25714bd6c97998fc9f1349a46cf974))
* **wip:** inject the destination ([409567b](https://github.com/brad-jones/doup/commit/409567bd51ab052ca8cbbd314d5cc2e706e449e5))
* **wip:** see if we can load the repo config file ([d33da7c](https://github.com/brad-jones/doup/commit/d33da7c56a348bcba0c7eb18be128b951ddc8dc8))
* **wip:** strategy pattern research ([058ccc1](https://github.com/brad-jones/doup/commit/058ccc1f76c1d30113ded83efe43c2d394b6ae44))
* **vscode:** disable rust-analyzer implicit drops inlay hints ([8338b6e](https://github.com/brad-jones/doup/commit/8338b6e4ca0e39cf0eba61326040af4264ed66ac))
* **apm:** add rust-analyzer lsp server ([c097203](https://github.com/brad-jones/doup/commit/c097203a69385a13964482403751be6416df1394))
* **wip:** add integration tests to pr checks ([9305c22](https://github.com/brad-jones/doup/commit/9305c2285a8ffc975fa91485e8e6e5b4ba6282d5))
* **bump:** versions ([9b7969a](https://github.com/brad-jones/doup/commit/9b7969a1dde5dcb3b64b11f5973ec0c92d1eb5a8))
* **wip:** this reverts commit 68075f4cc947c76564e2846c6603806ceb8dc7d0. ([bf27a34](https://github.com/brad-jones/doup/commit/bf27a346222cde74c5f2ed99d7081c1921377d1f))
* **wip:** committing this so I have it in history but going to revert strait away and not get distracted by sandbox stuff ([68075f4](https://github.com/brad-jones/doup/commit/68075f4cc947c76564e2846c6603806ceb8dc7d0))
* **wip:** skip linting for now so I can test the windows git stuff ([21d075a](https://github.com/brad-jones/doup/commit/21d075ad95258d2ceb6f1f6ff9dc268b44d955cf))
* **bump:** apm lock file ([33c5a50](https://github.com/brad-jones/doup/commit/33c5a50386cf74beec2044b4ba516134d38a4b82))
* **wip:** added a git lib ([e7a9796](https://github.com/brad-jones/doup/commit/e7a9796504f8c8d4d02bdf0c845743fe18fd962f))
* **wip:** fix typo in env var names again lol ([a73d0b2](https://github.com/brad-jones/doup/commit/a73d0b24c2c6fba27f89b23e64e239422ac9e73d))
* **wip:** fix type in env var name ([5dce63b](https://github.com/brad-jones/doup/commit/5dce63b922fea2bfcd616bb664a1d30962dae2d4))
* **wip:** small steps but lets see if this works as I expect it. ie: the repo config is printed in the gha job ([5c4def4](https://github.com/brad-jones/doup/commit/5c4def42dd3d24b347ec48e14662fcb131404f1b))
* **bump:** apm update ([52596cc](https://github.com/brad-jones/doup/commit/52596cc018d374391c36d0a7becbd0c7688ea379))
* **bump:** pixi version ([72fa7f3](https://github.com/brad-jones/doup/commit/72fa7f3ef682e30cf37d919cdee005051a18e7a2))
* added how to clone a repo notes ([6d51612](https://github.com/brad-jones/doup/commit/6d51612b73eafdf1a4e893f79b4792193fe45bdd))
* **wip:** added a new update workflow back into the picture ([3765d28](https://github.com/brad-jones/doup/commit/3765d28394850247f9c0a42276fe48f4f4522ac1))
* **wip:** decided that there will indeed be 2 layers of config ([ee23673](https://github.com/brad-jones/doup/commit/ee236739fa0b92b26c82c2f4d180cc69f7bc846d))
* **wip:** remove chrono ([d642073](https://github.com/brad-jones/doup/commit/d642073dbcf9c7bacd9e24a480e9c525dbc5bec2))
* **wip:** added some pr workflows ([05f3c11](https://github.com/brad-jones/doup/commit/05f3c116363acf0ac7d87e3713dc58c9f395c4bc))
* bump versions ([93cdf3f](https://github.com/brad-jones/doup/commit/93cdf3fea5cf9e2070a046ff0e73c52d24c13aa5))
* **wip:** use avrea in our main ci workflow ([b11941b](https://github.com/brad-jones/doup/commit/b11941bf244d33442fe18f418d3c388cbc6c99f4))
* **wip:** add remove sub command ([cc99e07](https://github.com/brad-jones/doup/commit/cc99e07dc7429abadea9d3b5e6f847b2eb20b764))
* **wip:** rename to benchmark workflow ([9346e27](https://github.com/brad-jones/doup/commit/9346e27726953f5c09cf6f2df498272fb4770bde))
* **wip:** make sccache on github just use a local dir ([e5971d8](https://github.com/brad-jones/doup/commit/e5971d89466e8cfea7bc4bf9ff29cbe099126eb1))
* **wip:** sccache on github still not working ([3a9a82c](https://github.com/brad-jones/doup/commit/3a9a82cc13e69c9c27f77db8a15b633fd2a0dd9f))
* **wip:** go back to the stable toolchain, how much slower is it ([f0338c1](https://github.com/brad-jones/doup/commit/f0338c18144ede32d309bcc1b06a90e7f161c3ad))
* **wip:** add sccache to github and namespace builds ([830714e](https://github.com/brad-jones/doup/commit/830714e9deb5822063c2f7ed8f62d111747b01c4))
* **wip:** add sccache to avrea build ([e48564b](https://github.com/brad-jones/doup/commit/e48564b14f263efe41237dbbc269359704a435f9))
* **wip:** benchmarking github, namespace and now avrea too ([cdb56d3](https://github.com/brad-jones/doup/commit/cdb56d36fe61f594febac43ab6b27b3b5e944e83))
* **wip:** benchmarking rust nightly ([75887ff](https://github.com/brad-jones/doup/commit/75887ff03ba3f5467439703dbfbae1315e44112c))
* **wip:** more powerrrrr ([e073af2](https://github.com/brad-jones/doup/commit/e073af21e24c065869babecde80792a524e34c18))
* **wip:** use more cpu ([5875aab](https://github.com/brad-jones/doup/commit/5875aab179d55aa54625fafa088f8a9e00481e14))
* **wip:** try out namespace runners ([067c98b](https://github.com/brad-jones/doup/commit/067c98b21559a797427a5e453924478149e85680))
* **wip:** added chrono just to see what happens with the cache ([b1d1ad4](https://github.com/brad-jones/doup/commit/b1d1ad448306cca169c0ce05e0ad93c107132671))
* **wip:** swapped out serde_yaml for serde-saphyr ([4898b13](https://github.com/brad-jones/doup/commit/4898b130a4197557ea626f0485b5f7040ca05016))
* **wip:** added a new sub command to test this cache ([5a8e87c](https://github.com/brad-jones/doup/commit/5a8e87cad8a3fb2448cfe956bdc22fe636c4ce7b))
* **wip:** try and fix this cache ([f23509b](https://github.com/brad-jones/doup/commit/f23509b9bc2f33315e9854d6c6942fd7e3d8f741))
* **wip:** install doup into the runner ([3478755](https://github.com/brad-jones/doup/commit/3478755e62126e1982beba3f816eac8d08262921))
* **wip:** debug where the binary is downloaded to ([2922495](https://github.com/brad-jones/doup/commit/2922495238b3cfd8245fefd72db0390160c0d421))
* **wip:** added a shorter path to testing the binary for real ([b0838a4](https://github.com/brad-jones/doup/commit/b0838a40e81cefa62f57b9841dee1f7a690a2bd7))
* **wip:** added a test suite ([828c5cb](https://github.com/brad-jones/doup/commit/828c5cba5e491b3ba78d464d0419b5ffd0e06aba))
* **wip:** remove the cross compilation stuff ([57ddefa](https://github.com/brad-jones/doup/commit/57ddefa473f418a2b6ed99f8358b771dea74d4c3))
* **wip:** more playing with caching ([ecf4bcd](https://github.com/brad-jones/doup/commit/ecf4bcdc06706fc61b4d01e35cd46ae580750700))
* **wip:** playing with pixi and rust in gha ([5800087](https://github.com/brad-jones/doup/commit/580008756d2f75f8eb5743adee08fb7a3b703fd0))
* **wip:** cache everything ([f3d1a10](https://github.com/brad-jones/doup/commit/f3d1a1032614ba8dfd849c328091c50f29235bce))
* **wip:** tell setup-rust-toolchain what target to install ([8672c39](https://github.com/brad-jones/doup/commit/8672c394440881713789f0fdd3ccf74210fbdfe2))
* **wip:** do not use pixi at all, try out setup-rust-toolchain ([782a939](https://github.com/brad-jones/doup/commit/782a9392faf7f8aa1a4a60669656cf3e58b9b8f4))
* **wip:** remove archive false ([58e4eab](https://github.com/brad-jones/doup/commit/58e4eab00ca525a618442eeed6a49eb230941712))
* **wip:** install musl-tools ([70670c7](https://github.com/brad-jones/doup/commit/70670c7a417c6b04b98071f0130c8c1589de4397))
* **wip:** added a gha workflow ([11e0f4a](https://github.com/brad-jones/doup/commit/11e0f4a20f5499f70592afa52406e0ad342dadd8))
* **wip:** added tokio for async and playing with zigbuild for cross compilation ([d27f3ad](https://github.com/brad-jones/doup/commit/d27f3ad19c5370d5f545753f2d8752d9af98e5d0))
* **update:** changing how we do git ([dfcfe90](https://github.com/brad-jones/doup/commit/dfcfe90b4c0989a7aa035dd76d8155d2a9e31c50))
* **update:** refinements to the plan ([e055611](https://github.com/brad-jones/doup/commit/e055611690b86ef50b2f6e06eeecdd319c78ec3e))
* **update:** the plan to build most of the functionality ([3bee070](https://github.com/brad-jones/doup/commit/3bee0708aa6f1e57fb438a0ae50ead301187818a))
* **wip:** re-arranged the clap cli, added a json schema and some other things ([3da88f4](https://github.com/brad-jones/doup/commit/3da88f4878a76c9c3edcaa20d66d1c25ae8e06a8))
* **cli:** split the wasm part out into it's own module ([1fca9fc](https://github.com/brad-jones/doup/commit/1fca9fc40d389d44b7580bcd981a6c092a71219d))
* **lefthook:** ensure all commands are prefixed with pixi correctly ([12b12fc](https://github.com/brad-jones/doup/commit/12b12fcf4e9fe4648af956e8d85f3db22a79f648))
* **init:** install node modules with bun ([c161f65](https://github.com/brad-jones/doup/commit/c161f659c5d193de4ea124220d708a1ce4e491ec))
* initial project scaffolding ([6566ca8](https://github.com/brad-jones/doup/commit/6566ca84e7edf4bc98251aa6762bfb2b61c03a24))
