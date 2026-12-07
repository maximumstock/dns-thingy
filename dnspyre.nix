{ pkgs }:

pkgs.buildGoModule rec {
  pname = "dnspyre-${version}";
  version = "3.12.0";

  src = pkgs.fetchFromGitHub {
    owner = "Tantalor93";
    repo = "dnspyre";
    rev = "v3.12.0";
    sha256 = "sha256-gHKT/MKdWedwDm7aVVZdS/F2ukhup1JTDu94Pq1VDoA=";
  };

  vendorHash = "sha256-dcr7I8G8BJd/4nlvy+Ig1So2S4PmVX/KthcPiPFP1Gg="; # lib.fakeSha256;

}
