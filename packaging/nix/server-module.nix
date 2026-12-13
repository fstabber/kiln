# Kiln Server as a NixOS service, or a Home Manager user service. The flake
# exposes it as `nixosModules.kiln-server` and `homeManagerModules.kiln-server`.
#
# The configuration file is written from these options on every start; the
# certificate is made on the first. See docs/server.md.
{ kilnPackages, home ? false }:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  inherit (lib) mkEnableOption mkIf mkOption types;
  cfg = config.services.kiln-server;
  toml = pkgs.formats.toml { };
  defaultData = if home then "${config.xdg.stateHome}/kiln-server" else "/var/lib/kiln-server";
  address = if lib.hasInfix ":" cfg.address then "[${cfg.address}]" else cfg.address;
  settings = {
    name = cfg.name;
    listen = "${address}:${toString cfg.port}";
    lan = cfg.lan;
    tailscale = cfg.tailscale;
    browser_sandbox = cfg.browserSandbox;
    tls = {
      cert = "tls/cert.pem";
      key = "tls/key.pem";
    };
  }
  // lib.optionalAttrs cfg.browser { preview_browser = lib.getExe cfg.browserPackage; }
  // cfg.settings;
  configFile = toml.generate "kiln-server.toml" settings;
  kiln = lib.getExe cfg.package;
  # Create the default certificate on first start, then install the declared settings.
  initArgs = lib.escapeShellArgs (
    [ "--name" settings.name "--listen" settings.listen ]
    ++ lib.optional settings.lan "--lan"
  );
  prepare = pkgs.writeShellScript "kiln-server-prepare" ''
    set -eu
    export PATH=${lib.makeBinPath [ pkgs.coreutils ]}
    data=${lib.escapeShellArg cfg.dataDir}
    mkdir -p "$data"
    chmod 700 "$data"
    if [ ! -f "$data/config.toml" ] && [ ! -e "$data/tls/cert.pem" ] && [ ! -e "$data/tls/key.pem" ]; then
      ${kiln} --data-dir "$data" init ${initArgs} >/dev/null
    fi
    install -m 600 ${configFile} "$data/config.toml"
    ${lib.optionalString (cfg.environmentFile != null) ''
      install -m 600 ${lib.escapeShellArg (toString cfg.environmentFile)} "$data/service.env"
    ''}
  '';
  path =
    cfg.packages
    ++ [ cfg.package ]
    ++ lib.optional cfg.browser cfg.browserPackage
    ++ lib.optional cfg.tailscale pkgs.tailscale;
  service = {
    Type = "exec";
    ExecStartPre = "${prepare}";
    ExecStart = "${kiln} --data-dir ${lib.escapeShellArg cfg.dataDir} serve";
    Restart = "on-failure";
    RestartSec = 5;
    # Signal only the server first, so it stops its agents itself and
    # continues their turns after it starts again.
    KillMode = "mixed";
    TimeoutStopSec = 30;
    UMask = "0077";
  };
in
{
  options.services.kiln-server = {
    enable = mkEnableOption "Kiln Server, which keeps coding agents working while clients come and go";
    package = mkOption {
      type = types.package;
      default = kilnPackages.${pkgs.stdenv.hostPlatform.system}.kiln-server;
      defaultText = lib.literalExpression "kiln.packages.\${system}.kiln-server";
      description = "The Kiln Server package. Updating the flake input updates the server; the service restarts with it.";
    };
    name = mkOption {
      type = types.str;
      default = if home then "Kiln Server" else config.networking.hostName;
      defaultText = "the host name";
      description = "What the server calls itself to clients.";
    };
    address = mkOption {
      type = types.str;
      default = "127.0.0.1";
      description = "The address to listen on. `lan` and `tailscale` add more.";
    };
    port = mkOption {
      type = types.port;
      default = 7443;
      description = "The port to listen on.";
    };
    lan = mkOption {
      type = types.bool;
      default = false;
      description = "Listen on every network, and offer the machine's local addresses to clients.";
    };
    tailscale = mkOption {
      type = types.bool;
      default = false;
      description = ''
        Listen on the machine's Tailscale addresses too, with a certificate from Tailscale.
        The service's account must be allowed to manage Tailscale (`tailscale set --operator=…`).
      '';
    };
    browser = mkOption {
      type = types.bool;
      default = true;
      description = "Render visualization previews with headless Chromium.";
    };
    browserPackage = mkOption {
      type = types.package;
      default = pkgs.chromium;
      defaultText = lib.literalExpression "pkgs.chromium";
      description = "The browser that renders previews.";
    };
    browserSandbox = mkOption {
      type = types.bool;
      default = true;
      description = "Run the preview browser in its sandbox. Turn off only where the host cannot give it one.";
    };
    packages = mkOption {
      type = types.listOf types.package;
      default = [ pkgs.git ];
      defaultText = lib.literalExpression "[ pkgs.git ]";
      example = lib.literalExpression "[ pkgs.git pkgs.claude-code pkgs.codex pkgs._1password-cli ]";
      description = "Programs on the server's PATH: the agents' command line tools and what they use.";
    };
    settings = mkOption {
      type = toml.type;
      default = { };
      example = {
        routes = [ "https://kiln.example.com" ];
        require_approval = true;
        secrets.references = [ "op://Kiln/" ];
      };
      description = "More of config.toml; see docs/server.md.";
    };
    environmentFile = mkOption {
      type = types.nullOr types.str;
      default = null;
      description = ''
        A file copied to service.env on each start: NAME=value lines for the server and its agents,
        such as API keys or op:// references. Keep it out of the Nix store, as with sops-nix.
      '';
    };
    dataDir = mkOption {
      type = types.str;
      default = defaultData;
      description = "The data folder: configuration, certificate, pairings and threads.";
    };
  }
  // lib.optionalAttrs (!home) {
    user = mkOption {
      type = types.str;
      default = "kiln";
      description = "The account the server and its agents run as. Sign the agents in as it.";
    };
    openFirewall = mkOption {
      type = types.bool;
      default = false;
      description = "Open the port in the firewall.";
    };
    protect = mkOption {
      type = types.bool;
      default = false;
      description = "Shield the server from the out-of-memory killer. Its agents still start at the normal score.";
    };
  };

  config = mkIf cfg.enable (
    if home then
      {
        systemd.user.services.kiln-server = {
          Unit = {
            Description = "Kiln Server";
            After = [ "network-online.target" ];
          };
          Service = service // {
            Environment = [ "PATH=${lib.makeBinPath path}:/run/wrappers/bin:${config.home.profileDirectory}/bin" ];
          };
          Install.WantedBy = [ "default.target" ];
        };
      }
    else
      {
        users.users.${cfg.user} = lib.mkIf (cfg.user == "kiln") {
          isSystemUser = true;
          group = "kiln";
          home = "/var/lib/kiln";
          createHome = true;
          description = "Kiln Server";
        };
        users.groups.kiln = lib.mkIf (cfg.user == "kiln") { };
        systemd.services.kiln-server = {
          description = "Kiln Server";
          wantedBy = [ "multi-user.target" ];
          wants = [ "network-online.target" ];
          after = [ "network-online.target" ] ++ lib.optional cfg.tailscale "tailscaled.service";
          inherit path;
          serviceConfig = service // {
            User = cfg.user;
            WorkingDirectory = config.users.users.${cfg.user}.home;
          } // lib.optionalAttrs cfg.protect { OOMScoreAdjust = -900; };
        };
        systemd.tmpfiles.rules = [ "d ${cfg.dataDir} 0700 ${cfg.user} - - -" ];
        networking.firewall.allowedTCPPorts = lib.optional cfg.openFirewall cfg.port;
      }
  );
}
