// Gradle 构建脚本仓库配置
//
// 重要：国内网络下 dl.google.com 通常不可达，而
// Android Gradle Plugin（AGP）只存在于 Google Maven。
// 因此这里把阿里云镜像放在首位，官方源作为兜底。

buildscript {
    repositories {
        // 阿里云镜像（含 Google、Maven Central、Gradle Plugin 三个仓库的代理）
        maven { url = uri("https://maven.aliyun.com/repository/google") }
        maven { url = uri("https://maven.aliyun.com/repository/central") }
        maven { url = uri("https://maven.aliyun.com/repository/gradle-plugin") }
        maven { url = uri("https://maven.aliyun.com/repository/public") }

        // 官方源兜底（能通时优先速度更快）
        google()
        mavenCentral()
        gradlePluginPortal()
    }
    dependencies {
        classpath("com.android.tools.build:gradle:9.5.2")
        classpath("org.jetbrains.kotlin:kotlin-gradle-plugin:2.2.10")
    }
}

allprojects {
    repositories {
        maven { url = uri("https://maven.aliyun.com/repository/google") }
        maven { url = uri("https://maven.aliyun.com/repository/central") }
        maven { url = uri("https://maven.aliyun.com/repository/public") }

        google()
        mavenCentral()
    }
}
