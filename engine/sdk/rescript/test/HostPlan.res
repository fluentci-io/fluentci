open Matrix

let provider: provider = {manager: #macports, backend: #rust, executable: "port"}
let base = task("build", "make", [], ".")
let build = base
  ->withPackageEnvironment([provider])
  ->withSharedResources(["db"])
  ->cachedWithOptions(["src"], ["out"], "make", ["Makefile"], true)
@module("node:assert/strict") external equal: ('a, 'a) => unit = "deepEqual"
@scope("JSON") @val external parse: string => JSON.t = "parse"

let defaults = parallel([base], 1)->compile
let inherited = parallel([base], 1)->withInheritedEnv(true)->compile
let configured = parallel([install("tools", ".", {manager: #homebrew}, ["jq"]), build], 2)
  ->withWorkspace(".", ["src"])
  ->withResourceDirectory(".locks")
  ->withMaxServices(3)
  ->compile

let () = {
  equal(parse(defaults), parse(`{"version":1,"inherit_env":false,"tasks":[{"id":"build","program":"make","args":[],"cwd":".","env":{},"needs":[]}],"jobs":1,"fail_fast":true}`))
  equal(parse(inherited), parse(String.replace(defaults, "false", "true")))
  equal(parse(configured), parse(`{
    "version":1,"inherit_env":false,"jobs":2,"fail_fast":true,"workspace":{"source":".","inputs":["src"]},
    "resource_dir":".locks","max_services":3,"tasks":[
      {"id":"tools","program":"","args":[],"cwd":".","env":{},"needs":[],
       "package_install":{"provider":{"manager":"homebrew"},"packages":["jq"]}},
      {"id":"build","program":"make","args":[],"cwd":".","env":{},"needs":[],"shared_resources":["db"],
       "package_environment":[{"manager":"macports","backend":"rust","executable":"port"}],
       "cache":{"inputs":["src"],"outputs":["out"],"toolchain":"make","toolchain_files":["Makefile"],"relocatable":true}}]
  }`))
}
