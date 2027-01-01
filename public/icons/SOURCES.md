# Embedded provider logo sources

These original upstream assets are bundled locally for the app and website demo.
They are not fetched at runtime. Brand names and marks belong to their respective
owners. Ollaya and Laya publish under Apache-2.0; stable-diffusion.cpp publishes
under MIT. Their original license files are included alongside the assets.

| Local asset | Official upstream source (pinned revision) |
| --- | --- |
| `ollaya.svg` | [Ollaya website logo](https://github.com/ollaya-dev/ollaya/blob/37fcfa9f8a35b6b389447ffca49e4b4242970f81/site/public/static/logo.svg) |
| `laya.svg` | [Laya logo mark](https://github.com/NandhaKishorM/laya/blob/fa9a2a7070b1789912a49ae24603bbfb1a78b001/assets/logo-mark.svg) |
| `sdcpp.png` | [stable-diffusion.cpp logo](https://github.com/leejet/stable-diffusion.cpp/blob/3f8527a46c54ecf4cb4ed6003da8e8982283c73c/assets/logo.png) |

Assets are copied without modification. `llamacpp_embedded` shares the existing
`llamacpp.png` asset with the llama.cpp server provider.

As of 2026-10-02, no project logo was found in the official repositories or
READMEs for [Kev](https://github.com/jaredpalmer/kev),
[Von](https://github.com/wfzyx/von), or [Decider](https://github.com/Mapika/decider).
They use the standard provider category icon. Kev's playground favicon is the
Vercel starter mark, so it is not used as Kev branding.

## Atlassian and Datadog MCP templates

- `atlassian.svg`: official Atlassian logo, https://atlassian.github.io/atlassian-mcp-server/images/atlassian_logo_brand_RGB.svg (upstream https://github.com/atlassian/atlassian-mcp-server). Atlassian trademark; used solely to identify the service, subject to https://www.atlassian.com/legal/trademark .
- `datadog.png`: official logo from Datadog documentation, https://docs.dd-static.net/img/dd-logo-n-200.png (linked by https://docs.datadoghq.com/mcp_server/setup/). Datadog trademark; used solely to identify the service, subject to https://www.datadoghq.com/legal/terms/ .

## Pi client template

- `pi.svg`: official Pi logo, https://pi.dev/logo.svg (byte-identical to https://pi.dev/logo-auto.svg, which the upstream README at https://github.com/earendil-works/pi embeds; retrieved 2026-10-10, SHA-256 `abd66e7868b2d24f0f0895f9237ee8a6dcb22337583b0dc54aeb595acecb4d6b`). Copied without modification. The Pi source code is MIT-licensed; the logo is not part of that repository and no separate logo license is published. Pi mark of its owners; used solely to identify the app.

## FastFlowLM provider

- `fastflowlm.png`: official FastFlowLM logo, [`assets/logo.png`](https://github.com/ROCm/FastFlowLM/blob/1405461da9328e382a8ccf408c1250049598bcc1/assets/logo.png) in the upstream repository (the image its README shows; retrieved 2026-10-11, SHA-256 `928588533d5e91186c855291a6805660a0ba986a0be87318803083cd62c2b47d`). Copied without modification. The repository is MIT-licensed; its license (`LICENSE_RUNTIME.txt` at revision `e5e33d9f64388f4e239eb6584493c76ef5a07231`) is included as `fastflowlm-LICENSE.txt`. FastFlowLM name and mark of their owners; used solely to identify the provider.

## LLM Gateway provider

- `llmgateway.svg`: official black symbol from LLM Gateway's [brand assets](https://llmgateway.io/brand), copied without modification from [`apps/ui/public/brand/logo-black.svg`](https://github.com/theopenco/llmgateway/blob/ba743696ea6db4b7a68ba764ddd70edc19fbb95d/apps/ui/public/brand/logo-black.svg) (retrieved 2026-10-14). The upstream repository licenses this content under AGPLv3; its [license notice](https://github.com/theopenco/llmgateway/blob/ba743696ea6db4b7a68ba764ddd70edc19fbb95d/LICENSE) is included as `llmgateway-LICENSE.txt`. Copyright (c) 2025-present LLMGateway, Inc. The name and mark belong to their owners and identify the provider without implying endorsement. The transparent monochrome mark is rendered white in dark mode.

## TypeSafe and Vercel providers

- `typesafe.png`: the official TypeSafe AI site icon, [original PNG](https://framerusercontent.com/images/aNFzSFxM4fjICmnibw7npfZjcQ.png) linked as the light- and dark-theme favicon by [typesafe.ai](https://typesafe.ai/) (retrieved 2026-10-14). Copied without modification. TypeSafe AI, Inc. owns the mark; no separate open-source asset license is published. Its proprietary materials are covered by the [site terms](https://typesafe.ai/legal/terms). Used solely to identify the TypeSafe provider, without implying endorsement.
- `vercel.svg`: the official black Vercel symbol from the [Geist brand guidelines](https://vercel.com/geist/brands), [original SVG](https://vercel.com/vc-ap-b3331f/_next/static/immutable/media/logo-vercel-light.1xgi91gcqswpt.svg) (retrieved 2026-10-14). Copied without modification. Used to identify Vercel AI Gateway under the brand guidelines and [terms of service](https://vercel.com/legal/terms); no open-source asset license is claimed. Vercel, the Vercel design, Next.js and related marks, designs and logos are trademarks or registered trademarks of Vercel, Inc. or its affiliates in the US and other countries.

Services without official bundled branding use the existing provider or MCP
category icon. This also applies when a bundled logo cannot load; emoji and
symbol substitutes are not used.

## VocalCord and NetGet MCP templates

Both projects are made by the LocalRouter team. Assets are copied without modification.

- `vocalcord.svg`: official VocalCord logo, served as https://vocalcord.io/favicon.svg (retrieved 2026-10-15, SHA-256 `f9697e083a55d925e8eb222ffa434dc323bfcb05f708dddfdfecdee4137acfcb`).
- `netget.svg`: official NetGet logo, served as https://netget.net/favicon.svg (upstream [site/favicon.svg](https://github.com/smotanacom/netget/blob/4e28f76fc2b24c96c110819455a48fbd4effde0a/site/favicon.svg), AGPL-3.0; retrieved 2026-10-15, SHA-256 `765111a04773983166e35a477b08dfc482149bdb5c312c3f21106cb96ed48116`).

## Gmail MCP template

- `gmail.png`: official Google Gmail product icon, copied without modification from https://www.gstatic.com/images/branding/product/2x/gmail_48dp.png (retrieved 2026-10-23). Google trademark, used only to identify the service under Google's brand terms (https://about.google/brand-resource-center/). No open-source license is claimed. Google Drive reuses the existing bundled `google-drive.png`.


## GitHub transparent mark and theme contrast

- `github.svg`: official Primer Octicons `mark-github-16.svg`, copied without modification from https://raw.githubusercontent.com/primer/octicons/main/icons/mark-github-16.svg (retrieved 2026-10-27). MIT license bundled as `github-LICENSE.txt` from https://github.com/primer/octicons/blob/main/LICENSE. GitHub owns the mark; used solely to identify the service. Replaces the opaque `github.png` in ServiceIcon.
- Transparent monochrome bundled marks are rendered white in dark mode using CSS filters. Colored logos and discovered favicons keep their original colors; no shared background is added.

## Android (website)

- `website/public/icons/android.svg`: official Android robot head, https://developer.android.com/static/images/brand/android-head_flat.svg (linked by https://developer.android.com/distribute/marketing-tools/brand-guidelines; retrieved 2026-12-27, SHA-256 `5f05dae657da9f31e5d4a09b7976f39881617f6b3e4d4562d9ee16295d250bdb`). Copied without modification. The Android robot is reproduced or modified from work created and shared by Google and used according to terms described in the Creative Commons 3.0 Attribution License. Android is a trademark of Google LLC.

## Password managers

- `bitwarden.svg`: official Bitwarden shield, [icons/icon.svg](https://github.com/bitwarden/brand/blob/a354b22f62a9c5fc52daf1ae28468f8fbcd83d9f/icons/icon.svg) of Bitwarden's brand repository (retrieved 2027-01-01, SHA-256 `e4adf52599f318a4f4d614b4c43c388139fe3ac5e7a120787a641595e601e66c`). Copied without modification. Bitwarden is a trademark of Bitwarden Inc.; no open-source license is claimed. Used solely to identify the password manager, without implying endorsement.
- `onepassword.svg`: official 1Password icon, [plugins/1password/assets/icon.svg](https://github.com/1Password/1password-codex-plugin/blob/16e409d9e33255f1374ff782ecd4f03dd9dc4654/plugins/1password/assets/icon.svg) of 1Password's own plugin repository (MIT; retrieved 2027-01-01, SHA-256 `7d94577e881e3c80da7e924e6f36724ed4e3493b8608268b62aa47798ae8ef44`). Copied without modification. 1Password is a trademark of AgileBits Inc. No license for the trademark is claimed. Used solely to identify the password manager, without implying endorsement.
- `keepassxc.svg`: official KeePassXC icon, [keepassxc.svg](https://github.com/keepassxreboot/keepassxc/blob/e34978152a4acb1952a666ea03c28c6f1e996f96/share/icons/application/scalable/apps/keepassxc.svg) by Lorenzo Stella (LGPL-2 according to the repository's COPYING; retrieved 2027-01-01, SHA-256 `46ac2bd17caa6d0b06bfb15c0692ed08d27245c8636d88b5a70fa2c484a8d11a`). Copied without modification. Stands for `.kdbx` files, which KeePassXC, KeePass and others write.
- `lastpass.png`: official LastPass icon, converted without other changes from the 64 px [icon of lastpass.com](https://www.lastpass.com/-/media/43c6c6862a08410a8ef34ab46a3a750b.ico) (retrieved 2027-01-01, SHA-256 of the original `6475f51aa2bebcd8090f6ff037d26cbe1a142f07d1411864c86452f3839c9418`). LastPass is a trademark of LastPass US LP. No license for the trademark is claimed. Used solely to identify the password manager, without implying endorsement.
- `protonpass.svg`: official Proton Pass icon, [applications/pass/src/favicon.svg](https://github.com/ProtonMail/WebClients/blob/eda401b23cb2edbc4721c9bff401e7960bb36a5b/applications/pass/src/favicon.svg) of Proton's web clients (GPL-3.0; retrieved 2027-01-01, SHA-256 `5d21d82614d299fe0fe4b0851c43f176a72553bc3d854d487bb5b259938c4de8`). Copied without modification. Proton Pass is a trademark of Proton AG. No license for the trademark is claimed. Used solely to identify the password manager, without implying endorsement.
- `keeper.png`: official Keeper symbol, [keeper-mini-yellow.png](https://github.com/Keeper-Security/branding/blob/efaefd9dd1aa9be3811f378488fe60328bd2ccb8/logos/icons/keeper-coin/full-color/keeper-mini-yellow.png) of Keeper's brand repository, which offers it to integrations (retrieved 2027-01-01, SHA-256 `f6643a44de0e7a68d96189c46cd4339f6e8d5befefdab14fe3a20ae60ef3f7f0`). Copied without modification. Keeper is a trademark of Keeper Security, Inc. No license for the trademark is claimed. Used solely to identify the password manager, without implying endorsement.
