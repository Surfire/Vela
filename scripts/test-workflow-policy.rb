#!/usr/bin/env ruby
# Check the effective token grants and entry points of the Actions workflows.
require "yaml"

class WorkflowPolicyError < StandardError; end

READ = { "contents" => "read" }.freeze
CI_VERIFY_READ = {
  "contents" => "read",
  "checks" => "read",
  "actions" => "read",
  "pull-requests" => "read"
}.freeze
CI_MACOS_VERIFY_READ = CI_VERIFY_READ.merge("statuses" => "read").freeze
CI_SCOPE_READ = CI_MACOS_VERIFY_READ
JOB_GRANTS = {
  "ci.yml" => {
    "scope" => CI_SCOPE_READ
  },
  "pages.yml" => { "deploy" => { "pages" => "write", "id-token" => "write" } },
  "release.yml" => {
    "build-macos" => CI_MACOS_VERIFY_READ,
    "build-android" => CI_VERIFY_READ,
    "build-windows" => CI_VERIFY_READ,
    "publish" => { "contents" => "write", "id-token" => "write", "attestations" => "write" }
  }
}.freeze
PAGES_REPOSITORY = "github.repository == 'Surfire/Vela'"

def expect(expected, actual, location)
  return if actual == expected

  raise WorkflowPolicyError, "#{location}: expected #{expected.inspect}, found #{actual.inspect}"
end

def check_permissions(name, workflow)
  default = workflow["permissions"]
  expect(READ, default, "#{name} default permissions")
  overrides = JOB_GRANTS.fetch(name, {})
  jobs = workflow.fetch("jobs")
  expect([], overrides.keys - jobs.keys, "#{name} jobs needing elevated permissions")
  jobs.each do |id, job|
    expect(overrides.fetch(id, READ), job.fetch("permissions", default), "#{name} / #{id} effective permissions")
  end
end

def events(workflow)
  # Psych uses YAML 1.1 and reads an unquoted "on" key as true.
  workflow.fetch("on") { workflow.fetch(true) }
end

def condition(value)
  value.strip.sub(/\A\$\{\{\s*/, "").sub(/\s*\}\}\z/, "").split.join(" ")
end

def check_ci(workflow)
  mac = workflow.fetch("jobs").fetch("verify-macos")
  steps = mac.fetch("steps")
  build = steps.find { |step| step["run"].to_s.include?("swift build") }
  tests = steps.find { |step| step["run"].to_s.include?("swift test") }
  raise WorkflowPolicyError, "Report Swift build and test stalls separately" if build.equal?(tests)
  [["macOS job", mac, 30], ["Swift build", build, 5], ["Swift tests", tests, 5]].each do |name, config, max|
    limit = config && config["timeout-minutes"]
    unless limit.is_a?(Integer) && (1..max).cover?(limit)
      raise WorkflowPolicyError, "#{name}: missing or excessive timeout (#{limit.inspect})"
    end
  end

  concurrency = workflow.fetch("concurrency")
  expect('ci-${{ github.workflow }}-${{ github.event_name }}-${{ github.ref }}',
         concurrency["group"], "CI event and ref isolation")
  expect("github.event_name == 'pull_request'", condition(concurrency.fetch("cancel-in-progress")),
         "Only supersede runs on the same PR because main pushes are path-scoped")
  expect(false, events(workflow).dig("workflow_dispatch", "inputs", "include_armv7", "default"),
         "CI manual include_armv7 default disabled")
end

def check_pages(workflow)
  triggers = events(workflow)
  expect(%w[push release workflow_dispatch], triggers.keys.sort, "Pages event set")
  expect(
    {
      "branches" => ["main"],
      "paths" => %w[site/** docs/brand/** docs/assets/** SKILL.md scripts/check-site-and-ui.py .github/workflows/pages.yml]
    },
    triggers.fetch("push"),
    "Pages main push filters"
  )
  expect({ "types" => ["published"] }, triggers.fetch("release"), "Pages release filter")

  jobs = workflow.fetch("jobs")
  build = jobs.fetch("build")
  deploy = jobs.fetch("deploy")
  expect(PAGES_REPOSITORY, condition(build.fetch("if")), "Pages build repository guard")
  expect(PAGES_REPOSITORY, condition(deploy.fetch("if")), "Pages deploy repository guard")
  expect(["build"], Array(deploy.fetch("needs")), "Pages deploy waits for the build")
  expect("github-pages", deploy.dig("environment", "name"), "Pages deploy environment")

  actions = build.fetch("steps").select { |step| step.key?("uses") }
  expect(%w[actions/checkout actions/upload-pages-artifact], actions.map { |step| step["uses"].split("@").first }, "Pages build actions")
  steps = deploy.fetch("steps")
  expect(["actions/deploy-pages"], steps.map { |step| step.fetch("uses", "").split("@").first }, "Pages deploy actions")
  expect(actions.last.dig("with", "name") || "github-pages", steps.first.dig("with", "artifact_name") || "github-pages", "Pages artifact handoff")
end

def check_release(workflow)
  triggers = events(workflow)
  expect(%w[push workflow_dispatch], triggers.keys.sort, "Release event set")
  expect({ "tags" => ["v*"] }, triggers.fetch("push"), "Release tag filter")
  inputs = triggers.fetch("workflow_dispatch").fetch("inputs")
  expect(true, inputs.dig("tag", "required"), "Manual release tag requirement")
  expect(true, inputs.dig("include_macos", "default"), "Manual release macOS default")
  expect(true, inputs.dig("include_windows", "default"), "Manual release Windows default")
  expect("auto", inputs.dig("include_armv7", "default"), "Manual release Android armv7 auto default")

  build_macos = workflow.fetch("jobs").fetch("build-macos")
  expect(
    "github.event_name != 'workflow_dispatch' || inputs.include_macos != false",
    condition(build_macos.fetch("if")),
    "Release macOS build trigger guard"
  )

  publish = workflow.fetch("jobs").fetch("publish")
  expect(%w[build-android build-macos build-windows], publish.fetch("needs").sort, "Release publish build dependencies")
  publish_guard = <<~CONDITION
    always() && !cancelled() &&
    (needs.build-macos.result == 'success' || needs.build-macos.result == 'skipped') &&
    needs.build-android.result == 'success' &&
    (needs.build-windows.result == 'success' || needs.build-windows.result == 'skipped')
  CONDITION
  expect(condition(publish_guard), condition(publish.fetch("if")), "Release publish result guard")
end

workflow_dir = ARGV.fetch(0, File.expand_path("../.github/workflows", __dir__))
workflows = Dir.glob(File.join(workflow_dir, "*.{yml,yaml}")).sort.to_h do |path|
  [File.basename(path), YAML.safe_load(File.read(path))]
end
workflows.each { |name, workflow| check_permissions(name, workflow) }
ci = workflows.fetch("ci.yml")
check_ci(ci)
ci_events = events(ci)
expect(%w[pull_request push workflow_dispatch], ci_events.keys.sort, "CI event set")
expect({ "branches" => ["main"] }, ci_events.fetch("push"), "CI main push filter")
expect(%w[schedule workflow_dispatch], events(workflows.fetch("soak.yml")).keys.sort, "Soak event set")
check_pages(workflows.fetch("pages.yml"))
check_release(workflows.fetch("release.yml"))

# Negative cases use the parsed production documents and the same policy.
release = workflows.fetch("release.yml")
pages = workflows.fetch("pages.yml")
mutations = [
  ["Unbounded macOS verification", -> {
    jobs = ci.fetch("jobs")
    mac = jobs.fetch("verify-macos").reject { |key, _| key == "timeout-minutes" }
    check_ci(ci.merge("jobs" => jobs.merge("verify-macos" => mac)))
  }],
  ["Path-scoped main run cancelled by unrelated push", -> {
    check_ci(ci.merge("concurrency" => ci.fetch("concurrency").merge("cancel-in-progress" => "github.event_name != 'workflow_dispatch'")))
  }],
  ["CI scope write permission", -> {
    scope = ci.fetch("jobs").fetch("scope")
    jobs = ci.fetch("jobs").merge("scope" => scope.merge("permissions" => { "contents" => "read", "statuses" => "write" }))
    check_permissions("ci.yml", ci.merge("jobs" => jobs))
  }],
  ["Release implicit permissions", -> { check_permissions("release.yml", release.reject { |key, _| key == "permissions" }) }],
  ["Release broad permissions", -> { check_permissions("release.yml", release.merge("permissions" => "write-all")) }],
  ["Release build elevated permissions", -> {
    jobs = release.fetch("jobs").merge("build-macos" => { "permissions" => "write-all" })
    check_permissions("release.yml", release.merge("jobs" => jobs))
  }],
  ["Pages deployment extra scope", -> {
    deploy = pages.fetch("jobs").fetch("deploy")
    jobs = pages.fetch("jobs").merge("deploy" => deploy.merge("permissions" => deploy.fetch("permissions").merge("contents" => "write")))
    check_permissions("pages.yml", pages.merge("jobs" => jobs))
  }],
  ["Pages missing build dependency", -> {
    jobs = pages.fetch("jobs")
    check_pages(pages.merge("jobs" => jobs.merge("deploy" => jobs.fetch("deploy").merge("needs" => []))))
  }],
  ["Release branch trigger", -> {
    check_release(release.merge("on" => events(release).merge("push" => { "branches" => ["main"] })))
  }],
  ["Release manual include_macos defaults to false", -> {
    wd = events(release).fetch("workflow_dispatch")
    inputs = wd.fetch("inputs").merge("include_macos" => wd.fetch("inputs").fetch("include_macos").merge("default" => false))
    check_release(release.merge("on" => events(release).merge("workflow_dispatch" => wd.merge("inputs" => inputs))))
  }],
  ["Release publish allows failed build-macos", -> {
    jobs = release.fetch("jobs")
    pub = jobs.fetch("publish").merge("if" => "always() && !cancelled() && needs.build-android.result == 'success'")
    check_release(release.merge("jobs" => jobs.merge("publish" => pub)))
  }]
]

mutations.each do |name, mutation|
  begin
    mutation.call
  rescue WorkflowPolicyError
    next
  end
  raise WorkflowPolicyError, "#{name}: invalid policy passed"
end
puts "[vela] Workflow permission and trigger policy passed (#{workflows.length} workflows, #{mutations.length} rejection cases)."
