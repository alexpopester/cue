{
  description = "Cue — a web UI and API for your scripts";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    flake-utils.url = "github:numtide/flake-utils";
  };

  outputs = { self, nixpkgs, flake-utils }:
    flake-utils.lib.eachDefaultSystem (system:
      let
        pkgs = nixpkgs.legacyPackages.${system};
        version = "0.0.1";

        # The SvelteKit UI (build-time only; embedded into the binary).
        # Dependencies come from the frozen pnpm lockfile, fetched as a
        # fixed-output derivation: update `hash` when web/pnpm-lock.yaml changes.
        web = pkgs.stdenvNoCC.mkDerivation (finalAttrs: {
          pname = "cue-web";
          inherit version;
          src = ./web;
          pnpmDeps = pkgs.fetchPnpmDeps {
            inherit (finalAttrs) pname version src;
            pnpm = pkgs.pnpm;
            fetcherVersion = 5;
            hash = "sha256-NRkwtpFixA1+W1m9Ugk/PXkSo5AtowCjTdPrSluM/98=";
          };
          nativeBuildInputs = [ pkgs.nodejs_22 pkgs.pnpm pkgs.pnpmConfigHook ];
          buildPhase = "runHook preBuild; pnpm build; runHook postBuild";
          installPhase = "runHook preInstall; cp -r build $out; runHook postInstall";
        });

        # `cue` with OIDC (and so TLS), like `just build` and the Docker image.
        cue = pkgs.rustPlatform.buildRustPackage {
          pname = "cue";
          inherit version;
          src = pkgs.lib.cleanSourceWith {
            src = ./.;
            filter = path: _type:
              let rel = pkgs.lib.removePrefix (toString ./. + "/") (toString path);
              in !(pkgs.lib.hasPrefix "web/" rel || rel == "web" || pkgs.lib.hasPrefix "deploy" rel
                   || pkgs.lib.hasPrefix "examples" rel);
          };
          cargoLock.lockFile = ./Cargo.lock;
          cargoBuildFlags = [ "-p" "cue-cli" ];
          buildFeatures = [ "oidc" ];
          # Here libsqlite3-sys links nixpkgs' SQLite rather than its bundled
          # copy, so SQLite security fixes arrive with nixpkgs updates.
          nativeBuildInputs = [ pkgs.pkg-config ];
          buildInputs = [ pkgs.sqlite ];
          preBuild = ''
            mkdir -p web
            cp -r ${web} web/build
          '';
          # The test suite runs in CI (it spawns servers and supervisors).
          doCheck = false;
          meta = {
            description = "A web UI and API for running your scripts";
            license = with pkgs.lib.licenses; [ mit asl20 ];
            mainProgram = "cue";
          };
        };
      in {
        packages = {
          default = cue;
          inherit cue web;
        };

        devShells.default = pkgs.mkShell {
          packages = with pkgs; [
            cargo rustc rustfmt clippy rust-analyzer
            nodejs_22 pnpm
            just
          ];
          # Browser tests: nixpkgs' Playwright browsers (npm's downloads don't
          # run on NixOS). Keep @playwright/test pinned to this version.
          PLAYWRIGHT_BROWSERS_PATH = "${pkgs.playwright-driver.browsers}";
          PLAYWRIGHT_SKIP_VALIDATE_HOST_REQUIREMENTS = "true";
        };
      });
}
