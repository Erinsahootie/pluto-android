#!/bin/sh
# Gradle wrapper launcher (written manually 2026-12-17: the
# sandbox kills Gradle's daemon before `gradle wrapper` can
# generate the stock script; this does the same job — run
# GradleWrapperMain from gradle/wrapper/gradle-wrapper.jar).
# Regenerate with `gradle wrapper` on a normal machine.
APP_HOME=$(cd "$(dirname "$0")" && pwd)
if [ -n "$JAVA_HOME" ]; then JAVACMD="$JAVA_HOME/bin/java"; else JAVACMD=java; fi
exec "$JAVACMD" -classpath "$APP_HOME/gradle/wrapper/gradle-wrapper.jar" \
  org.gradle.wrapper.GradleWrapperMain "$@"
