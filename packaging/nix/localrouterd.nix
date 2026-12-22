# LocalRouter without a UI for Nix, repackaged from the released Linux archive
# (scripts/package-server.sh) for the same reason as ./package.nix.
#
# The version and hashes live in ./sources.json; see ./package.nix.
{
  lib,
  stdenv,
  fetchurl,
  autoPatchelfHook,
  openssl,
  zlib,
}:

let
  sources = lib.importJSON ./sources.json;

  # Nix system -> architecture in the release asset name.
  assetArch = {
    x86_64-linux = "x64";
    aarch64-linux = "arm64";
  };

  system = stdenv.hostPlatform.system;
  arch = assetArch.${system} or (throw "localrouterd: unsupported system ${system}");
in
stdenv.mkDerivation {
  pname = "localrouterd";
  inherit (sources) version;

  src = fetchurl {
    url = "https://github.com/LocalRouter/LocalRouter/releases/download/v${sources.version}/localrouterd-${sources.version}-linux-${arch}.tar.gz";
    sha256 = sources.localrouterdSha256.${system};
  };

  nativeBuildInputs = [ autoPatchelfHook ];

  buildInputs = [
    stdenv.cc.cc.lib # libgcc_s, libstdc++
    openssl
    zlib
  ];

  dontConfigure = true;
  dontBuild = true;

  # The program looks for the browser UI next to its own file, which a link in
  # bin/ does not change.
  installPhase = ''
    runHook preInstall

    install -Dm755 localrouterd "$out/lib/localrouterd/localrouterd"
    cp -r ui "$out/lib/localrouterd/ui"
    mkdir -p "$out/bin"
    ln -s ../lib/localrouterd/localrouterd "$out/bin/localrouterd"

    runHook postInstall
  '';

  meta = {
    description = "LocalRouter without a UI, controlled from the desktop app or a browser";
    homepage = "https://localrouter.ai";
    downloadPage = "https://github.com/LocalRouter/LocalRouter/releases";
    changelog = "https://github.com/LocalRouter/LocalRouter/releases/tag/v${sources.version}";
    license = lib.licenses.agpl3Plus;
    sourceProvenance = [ lib.sourceTypes.binaryNativeCode ];
    platforms = builtins.attrNames assetArch;
    mainProgram = "localrouterd";
  };
}
