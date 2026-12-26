# Fold `dependencies = [ ... ];` blocks in a .nix file onto one line each.
#
# A block is found by bracket depth, not by looking for the next `];`, so nested
# lists inside an entry (for example `features = [ "default" ];`) are handled.
# Blocks that contain a `#` comment are left alone: joining across a `#` would
# swallow the rest of the line into the comment and change what the code says.
#
# Usage: nu scripts/fold-nix.nu [file]   (defaults to Cargo.nix)

def occurrences [s: string, ch: string] {
  ($s | str length) - (($s | str replace -a $ch "" | str length))
}

def main [p?: string] {
  let path = ($p | default "Cargo.nix")
  let lines = (open $path | lines | collect)
  let n = ($lines | length)
  mut out = []
  mut i = 0
  while $i < $n {
    let l = ($lines | get $i)
    let t = ($l | str trim)
    mut folded = false
    let is_deps = (($t | str starts-with "dependencies =") or ($t | str starts-with "dependencies="))
    if ($is_deps and ($t | str ends-with "[") and (not ($t | str contains "]"))) {
      mut depth = ((occurrences $l "[") - (occurrences $l "]"))
      mut j = $i + 1
      while ($j < $n and $depth > 0) {
        let lj = ($lines | get $j)
        $depth = $depth + (occurrences $lj "[") - (occurrences $lj "]")
        $j = $j + 1
      }
      if $depth == 0 {
        let block = (($lines | skip $i) | take ($j - $i))
        let has_comment = ($block | any {|x| (($x | str contains "#") or ($x | str contains "/*") or ($x | str contains "*/")) })
        if (not $has_comment) {
          let left = ($l | str trim --left)
          let indent_len = ($l | str length) - ($left | str length)
          mut indent = ""
          if $indent_len > 0 {
            let last = $indent_len - 1
            $indent = ($l | str substring 0..$last)
          }
          let joined = ($block | each {|x| $x | str trim } | str join " ")
          $out = $out | append ([($indent) ($joined)] | str join "")
          $folded = true
          $i = $j
        }
      }
    }
    if (not $folded) {
      $out = $out | append $l
      $i = $i + 1
    }
  }
  let text = ($out | str join "\n")
  ($text + "\n") | save --force $path
}
