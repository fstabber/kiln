# Changelog

## [0.2.3](https://github.com/fstabber/kiln/compare/v0.2.2...v0.2.3) (2026-12-18)


### Features

* **app:** enable Linux browser tabs and agent control with cursors on Linux and macOS ([de3bc50](https://github.com/fstabber/kiln/commit/de3bc506a2846f7bf2017cbcde8411f97c785b9f))
* **app:** run locally configured ACP agents ([0181a02](https://github.com/fstabber/kiln/commit/0181a025dc95d28190b5a9151190a57bd54df74e))
* **app:** show a Dev badge for source and Nix builds ([b5221ac](https://github.com/fstabber/kiln/commit/b5221ac4d341415f323bf24b4da706eab2269919))
* **app:** show agent options beside the model picker ([267cd91](https://github.com/fstabber/kiln/commit/267cd918da79839d606c20e10b9674d4c77b0c9d))


### Performance

* **app:** save only the threads that changed ([5372c00](https://github.com/fstabber/kiln/commit/5372c0042b7dd85c32ba96511ba759a1897038bd))

## [0.2.2](https://github.com/fstabber/kiln/compare/v0.2.1...v0.2.2) (2026-12-16)


### Features

* **app:** show server threads in the shared sidebar ([3b7eeb1](https://github.com/fstabber/kiln/commit/3b7eeb1599ba01703eb52a8933c0fc7425fbe0a1))


### Fixes

* **app:** wrap usage limit cards so rings do not clip ([f9d3430](https://github.com/fstabber/kiln/commit/f9d34308d5f353eaa0b2bc5b5eb124b082dcf3e6))

## [0.2.1](https://github.com/fstabber/kiln/compare/v0.2.0...v0.2.1) (2026-12-15)


### Features

* **app:** add Antigravity and list models as providers report them ([2227711](https://github.com/fstabber/kiln/commit/2227711dae97a87ae832ce9bc13b17de5074031f))

## [0.2.0](https://github.com/fstabber/kiln/compare/v0.1.8...v0.2.0) (2026-12-15)


### Features

* **app:** complete the desktop coding review workflow ([8b39dd3](https://github.com/fstabber/kiln/commit/8b39dd3ea5b44c268e09f5c39df7b791d70db793))
* **app:** move permission defaults to the Providers settings ([1094a7b](https://github.com/fstabber/kiln/commit/1094a7bac17b9ee364b0cf4dc70bbad01b860a5a))


### Fixes

* **server:** show usage for --help after a command ([b85f96b](https://github.com/fstabber/kiln/commit/b85f96b191951414b254821b34ecf34c1904a45d))


### Chores

* **release:** prepare Kiln 0.2.0 ([be2b1cb](https://github.com/fstabber/kiln/commit/be2b1cb07e673ba2caf1e63ede6c34d16a4fac85))

## [0.1.8](https://github.com/fstabber/kiln/compare/v0.1.7...v0.1.8) (2026-12-15)


### Fixes

* **release:** bump kiln-server with the other crates ([05c83e6](https://github.com/fstabber/kiln/commit/05c83e6abdf9f05b3610dd79d3b3fb6f019d062a))

## [0.1.7](https://github.com/fstabber/kiln/compare/v0.1.6...v0.1.7) (2026-12-15)


### Features

* **app:** add trusted project actions ([ace9ad3](https://github.com/fstabber/kiln/commit/ace9ad31cb97f76572acf6b529eed4a4f57e9a4f))
* **app:** answer server approvals and review checkout changes ([58abffc](https://github.com/fstabber/kiln/commit/58abffc5fdf07021bbd7c94b09cf023b2878dd09))
* **app:** answer server secret requests from the desktop ([7204064](https://github.com/fstabber/kiln/commit/7204064ade265e4c4e5e8c34901fc6971a6ab049))
* **app:** capture previews with the headless renderer ([61a8cdf](https://github.com/fstabber/kiln/commit/61a8cdf3890ea008487a0bde6d43083b26411e2c))
* **app:** commit reviewed changes and hand them off between checkouts ([bc391c2](https://github.com/fstabber/kiln/commit/bc391c28672f5675a7bf3337ac56af9e2869b967))
* **app:** connect to self-hosted Kiln Server ([895ff6c](https://github.com/fstabber/kiln/commit/895ff6c5778ecbd70105827f168538880853636f))
* **server:** add self-hosted Kiln Server ([981fc15](https://github.com/fstabber/kiln/commit/981fc158f580e429ad87656004d8335b4a150ab0))


### Fixes

* **app:** improve code snippet selection and scrolling ([1e8cf04](https://github.com/fstabber/kiln/commit/1e8cf04b127f9e8b637609581c9804fb869a1585))
* **app:** improve image attachments in chat ([96b24af](https://github.com/fstabber/kiln/commit/96b24afde219905480938d8424c823cc7d77a7d6))


### Performance

* **nix:** speed up Kiln installs and updates ([678851b](https://github.com/fstabber/kiln/commit/678851b0abf19535a21f6073db75bdf9a0c25dee))

## [0.1.6](https://github.com/fstabber/kiln/compare/v0.1.5...v0.1.6) (2026-12-08)


### Features

* **app:** add a per-thread terminal drawer ([96202ea](https://github.com/fstabber/kiln/commit/96202ea2a26ad77f27070a3cd743ee5d0f511844))
* **app:** save an image with a right click in the transcript or lightbox ([4e3d6a3](https://github.com/fstabber/kiln/commit/4e3d6a3f8ae3ec70550393290c59fdf68ab5a666))

## [0.1.5](https://github.com/fstabber/kiln/compare/v0.1.4...v0.1.5) (2026-12-08)


### Features

* **app:** add /side and /btw side chats beside the thread ([3df723d](https://github.com/fstabber/kiln/commit/3df723dd63b206691c14434411cfadd8aa40ad8d))
* **app:** choose how much agent activity the conversation shows ([d3ddc59](https://github.com/fstabber/kiln/commit/d3ddc59bdd807d39a61dde57c83812defd69f9fc))
* **app:** cite selected reply text in the composer ([221dcca](https://github.com/fstabber/kiln/commit/221dcca5bf1750bcc85fd09c1e23a61c5649fb8f))
* **app:** turn very large pastes into a text attachment ([39252b3](https://github.com/fstabber/kiln/commit/39252b34584ddc0b48ce4b1686181b2f912093f1))


### Fixes

* **app:** keep the thread usable when the window is made small ([92b0f5b](https://github.com/fstabber/kiln/commit/92b0f5be7fc1ead400e89205022f8aba623f7890))
* **app:** restore undo in text fields ([3f4db5b](https://github.com/fstabber/kiln/commit/3f4db5bfb04ecfec8eb0666cd50fadc9436b50bb))

## [0.1.4](https://github.com/szpolny/kiln/compare/v0.1.3...v0.1.4) (2026-12-05)


### Features

* **app:** add shortcuts for pickers, thread navigation and panel tabs ([6852e94](https://github.com/szpolny/kiln/commit/6852e9414e666b9a82ac65a58de6713ccdaacc6e))
* **app:** compact a thread automatically at 400k tokens ([36f30b0](https://github.com/szpolny/kiln/commit/36f30b0f9c82b57548ed9148c9404413d4ab6c9a))
* **app:** find text within a conversation ([99b5d15](https://github.com/szpolny/kiln/commit/99b5d15f35a1b42589ffbeb0a8c85a27ac8a6c16))
* **app:** list agent commands and skills in the composer, with /compact and /clear ([5955c3d](https://github.com/szpolny/kiln/commit/5955c3dc2d44305f80c94d68b81ff96eb68b3efe))
* **app:** show a background command's live output ([7b0bffd](https://github.com/szpolny/kiln/commit/7b0bffd14102ba269b02fedb8061caeb40c59a7c))


### Fixes

* clear build warnings on every platform ([708cbd7](https://github.com/szpolny/kiln/commit/708cbd718c935169565391627c0fa581812a99fe))

## [0.1.3](https://github.com/szpolny/kiln/compare/v0.1.2...v0.1.3) (2026-12-04)


### Features

* **app:** add hover copy buttons to messages ([64eadd1](https://github.com/szpolny/kiln/commit/64eadd1acee45b47f0ecb6d4d07853a5cff7c022))
* **app:** rename threads and regenerate a thread's title ([de5a0c8](https://github.com/szpolny/kiln/commit/de5a0c82beb40d9b10b7c2a1e260d124ee42e761))
* **app:** soften the Kiln palette and add Graphite and Sage themes ([24cc616](https://github.com/szpolny/kiln/commit/24cc6161b71d17f009b640622227eed47fa9cd64))
* **app:** steer queued follow-ups ([8f8a547](https://github.com/szpolny/kiln/commit/8f8a547510a58f8a226efda7f1d631e9cec9b374))
* **app:** undo thread delete, settle and pin, and confirm deleting threads with messages ([485d0c7](https://github.com/szpolny/kiln/commit/485d0c770175231f866024d036d2b8297d4fc521))
* **app:** undo, redo and prompt recall in the composer ([8fe2087](https://github.com/szpolny/kiln/commit/8fe2087381e6629b1cb9784aebcf5455c381ec56))


### Fixes

* **app:** drop the window-button gap above the sidebar logo in macOS fullscreen ([290ce1b](https://github.com/szpolny/kiln/commit/290ce1bb8ff43d2f9924f0a6defbd2c51f6c3b90))
* **app:** preserve history across state file changes ([75e0efb](https://github.com/szpolny/kiln/commit/75e0efba77d6a7a0c090bcd94e30f10210900cba))
* **app:** return keyboard focus to threads after using the browser ([509b2da](https://github.com/szpolny/kiln/commit/509b2da004a45df3035b095f98eeac26ffeb4b34))
* **app:** show Kiln branding in Windows Task Manager ([419c965](https://github.com/szpolny/kiln/commit/419c96504d46b88b56e416c932ab69cf6213c100))
* **app:** start new threads with the right panel closed ([95051a7](https://github.com/szpolny/kiln/commit/95051a7451f7e320beaf083a46d0de376017b420))

## [0.1.2](https://github.com/szpolny/kiln/compare/v0.1.1...v0.1.2) (2026-12-03)


### Features

* **agent:** hold OpenCode turns for background commands and show Codex output ([15ec3f0](https://github.com/szpolny/kiln/commit/15ec3f061cafa9d6ac0d092c3804507079cca7a7))
* **agent:** keep Codex turns open while background commands run ([bcbb1dd](https://github.com/szpolny/kiln/commit/bcbb1dd508e5c9dde85528a47726b117f5b1b275))
* **agent:** use each provider's native goal for /goal ([4e52f08](https://github.com/szpolny/kiln/commit/4e52f080fd82e67555d7c887b12197eff32fa788))
* **agent:** wake Codex when a background command finishes ([4955930](https://github.com/szpolny/kiln/commit/4955930c98a5ebe3da52b0ea9ed8ab1dd80d927c))
* **app:** show background commands and stop them one at a time ([323b930](https://github.com/szpolny/kiln/commit/323b930d7b7636e8c104d4845704144c8748c0a3))


### Fixes

* **agent:** pass the agent tests on Windows ([ce6402e](https://github.com/szpolny/kiln/commit/ce6402ef96d546b9eab70eed72e200d74f4396c7))
* **agent:** print Codex test fixture JSON the same on every shell ([fcd61cf](https://github.com/szpolny/kiln/commit/fcd61cf14d687a854b49675e397417d51d8366ec))
* **app:** say Working, not Thinking, once the agent has produced output ([4cbbae6](https://github.com/szpolny/kiln/commit/4cbbae63bacaf6714d1b72b2798cf5384cda54b8))

## [0.1.1](https://github.com/szpolny/kiln/compare/v0.1.0...v0.1.1) (2026-12-02)


### Features

* **app:** add /goal command and agent-set goals ([620f12a](https://github.com/szpolny/kiln/commit/620f12a75b8d0b6f4e06e26305b1d1fa98e51ba8))


### Chores

* **release:** ship features as patches and release goals as 0.1.1 ([a797514](https://github.com/szpolny/kiln/commit/a7975146146e6a6c53ed1d4beddc376d7501efc2))

## [0.1.0](https://github.com/szpolny/kiln/compare/v0.0.8...v0.1.0) (2026-12-02)


### Chores

* promote Kiln to alpha ([00970e4](https://github.com/szpolny/kiln/commit/00970e46a3bbd040f4d9a8cc3524976acab33dd3))

## [0.0.8](https://github.com/szpolny/kiln/compare/v0.0.7...v0.0.8) (2026-12-02)


### Features

* **agent:** recover turns after sleep or connection loss ([a7e7a89](https://github.com/szpolny/kiln/commit/a7e7a895b91abbcccc5b79898b0a02118194f661))
* **app:** initialize Git from the Changes panel ([331c033](https://github.com/szpolny/kiln/commit/331c03319eba1c445c5da543b0c2853b4b5da3ef))


### Fixes

* **agent:** drain stdin in the Claude test fixture ([21f10ef](https://github.com/szpolny/kiln/commit/21f10ef9b838300e8c18daaec11d3e4d40dc749a))
* **app:** pause interrupted responses and offer resume after quit ([05a6883](https://github.com/szpolny/kiln/commit/05a6883068ec82a3b7a4521474351f7b78c9f844))


### Performance

* **app:** keep UI responsive during agent activity ([f92f9c1](https://github.com/szpolny/kiln/commit/f92f9c1e32880527d0e1f3a32ea258e46e8c7ab1))

## [0.0.7](https://github.com/szpolny/kiln/compare/v0.0.6...v0.0.7) (2026-12-02)


### Features

* **app:** show thread title and message start in notifications ([a31cc5d](https://github.com/szpolny/kiln/commit/a31cc5d429b720843d827f03a938f9d321d37264))


### Fixes

* **agent:** keep Claude turns open while background commands run ([4d20ec0](https://github.com/szpolny/kiln/commit/4d20ec02f31c3ac259cf42b96c0b1052068ba4c4))
* **agent:** stop Claude turns from hanging after the result ([671c238](https://github.com/szpolny/kiln/commit/671c238f43edd44a1d7e8fc0dbb3fe8dda517078))
* **app:** keep the last usable window frame when Kiln closes on Windows ([618e385](https://github.com/szpolny/kiln/commit/618e385c6603d63346e240731e028a681fcf9360))


### Performance

* **app:** send scratch and preview instructions only when a provider session starts ([8989054](https://github.com/szpolny/kiln/commit/898905427fbbdc183d2c7d090812485019921efd))

## [0.0.6](https://github.com/szpolny/kiln/compare/v0.0.5...v0.0.6) (2026-12-01)


### Features

* **agent:** add OpenCode provider over ACP ([ede8d77](https://github.com/szpolny/kiln/commit/ede8d7782871fff8c70de800ccf2483c608503c2))
* **app:** rebuild the model picker for large OpenCode catalogs ([767ac4f](https://github.com/szpolny/kiln/commit/767ac4fcbe3104b56b4a02f672a2b2458d79b4f9))


### Fixes

* **app:** embed the Kiln icon in the Windows executable ([8aefcfc](https://github.com/szpolny/kiln/commit/8aefcfcfbeddb9b5271205cd2bc9afaaf831fafb))
* **app:** render local images given as Windows drive paths ([25d7c90](https://github.com/szpolny/kiln/commit/25d7c90c08417213a041de9935943694c8fd25be))

## [0.0.5](https://github.com/szpolny/kiln/compare/v0.0.4...v0.0.5) (2026-12-01)


### Fixes

* **agent:** discover providers in macOS app launches ([685355b](https://github.com/szpolny/kiln/commit/685355b053bb124f9a0d5fcf67333fac3b27e7a1))

## [0.0.4](https://github.com/szpolny/kiln/compare/v0.0.3...v0.0.4) (2026-12-01)


### Features

* **app:** let approvals be granted for a whole thread and edit its policy ([58865e7](https://github.com/szpolny/kiln/commit/58865e7ad691dd97458cc8cda08b72f4709c513a))
* **release:** derive the maturity stage from the version ([b13bc01](https://github.com/szpolny/kiln/commit/b13bc013fd6c93e19b318bf10e9b96e64b441d53))


### Fixes

* **app:** show folder and detect open-in apps on Windows ([e7c62fd](https://github.com/szpolny/kiln/commit/e7c62fd5bc2fcde713fe5d49190cfb59c9a85728))

## [0.0.3](https://github.com/szpolny/kiln/compare/v0.0.2...v0.0.3) (2026-11-30)


### Fixes

* **app:** restore the window on its saved monitor on Windows and set a minimum size ([c6f3cf7](https://github.com/szpolny/kiln/commit/c6f3cf714b2879219482fb78fa9c3f1070032f6d))

## [0.0.2](https://github.com/szpolny/kiln/compare/v0.0.1...v0.0.2) (2026-11-30)


### Features

* **app:** add provider settings with detection and install guidance ([a5972b4](https://github.com/szpolny/kiln/commit/a5972b4ac8e5812c248e3661f3cb4fce26926729))
* **app:** draw window controls in the Windows title bar ([d3f050a](https://github.com/szpolny/kiln/commit/d3f050a61f79972166a15c54dfedfcd4d2a6a88c))


### Fixes

* **app:** show a text cursor over conversation text ([96d91f0](https://github.com/szpolny/kiln/commit/96d91f0275668d1e0cb6a70cc6e4ee042ee58e35))
* **app:** show the Kiln name and icon on Windows notifications ([ba3cdd3](https://github.com/szpolny/kiln/commit/ba3cdd37604cb735958566b167fbe375e1adea7a))

## 0.0.1 (2026-11-30)


### Features

* **app:** keep collapsed settled threads closed and add a home view ([9523cfe](https://github.com/szpolny/kiln/commit/9523cfe1453a2949097f1cc071d795e70aa758e0))
* **app:** mark Kiln as pre-alpha beside the sidebar wordmark ([ad46bd2](https://github.com/szpolny/kiln/commit/ad46bd29d6ca9aae5414cae0fa76d58691340042))
* **app:** show draft attachments as tiles with image thumbnails ([79d3115](https://github.com/szpolny/kiln/commit/79d31152cdad87ad1b4c2706011431f5ae3e7a56))
* publish pre-alpha releases and update from them in the app ([d1a52a2](https://github.com/szpolny/kiln/commit/d1a52a23148413986ec1bdf42b7b926084af2b69))


### Fixes

* **packaging:** expand the staged binary path in Linux packages ([a6d0670](https://github.com/szpolny/kiln/commit/a6d067092e12061528076014699dc9f05516de91))
