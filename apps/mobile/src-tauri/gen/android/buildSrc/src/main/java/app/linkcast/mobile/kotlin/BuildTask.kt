import java.io.File
import org.gradle.api.DefaultTask
import org.gradle.api.GradleException
import org.gradle.api.tasks.Input
import org.gradle.api.tasks.TaskAction

/**
 * Rust 构建任务（定制版）
 *
 * 原版调用 `pnpm tauri android android-studio-script`，在国内 Windows 下有两个问题：
 *   1. Gradle daemon 的 PATH 不含 pnpm 所在目录，找不到 pnpm.bat
 *   2. pnpm 会重新完整编译 Rust（构建脚本已编过，重复劳动）
 *
 * 本版本：
 *   - 按 target 检查产物是否存在，存在就跳过
 *   - 缺失时给出精确的手动构建命令
 *   - 只关心我们实际要打包的架构（arm64）
 */
abstract class BuildTask : DefaultTask() {
    @Input
    var rootDirRel: String? = null

    @Input
    var projectDir: String? = null

    @Input
    var target: String? = null

    @Input
    var release: Boolean? = null

    @TaskAction
    fun assemble() {
        val tgt = target ?: throw GradleException("target cannot be null")
        val isRelease = release ?: false

        // projectDir = <repo>/apps/mobile/src-tauri
        // 仓库根 = projectDir/../../..  （src-tauri → mobile → apps → root）
        val srcTauriDir = File(projectDir ?: throw GradleException("projectDir cannot be null"))
        val repoRoot = srcTauriDir.parentFile?.parentFile?.parentFile
            ?: throw GradleException("无法定位仓库根目录")

        val profileDir = if (isRelease) "release" else "debug"
        val soFile = File(repoRoot, "target/" + tgt + "/" + profileDir + "/liblinkcast_mobile_app_lib.so")

        if (soFile.exists() && soFile.length() > 1024) {
            val mb = soFile.length() / 1024 / 1024
            logger.lifecycle("[rust] ready: " + soFile.name + " (" + mb + " MB) for " + tgt)
            return
        }

        // 只强制要求 arm64（本项目目标设备是 ARM64）；
        // 其他架构缺失时只警告，避免阻塞打包。
        val isArm64 = tgt == "aarch64-linux-android" || tgt == "arm64"
        if (!isArm64) {
            logger.warn("[rust] 跳过缺失的非目标架构: " + tgt)
            return
        }

        val cmd = if (isRelease) "-Release" else ""
        val hint = buildString {
            appendLine()
            appendLine("[rust] 找不到库: " + soFile.absolutePath)
            appendLine()
            appendLine("请先在仓库根目录构建:")
            appendLine("  cd " + repoRoot.absolutePath)
            appendLine("  .\\build-android.ps1 -Abi arm64 " + cmd)
            appendLine()
        }
        throw GradleException(hint)
    }
}
